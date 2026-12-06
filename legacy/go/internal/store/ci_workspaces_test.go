package store

import (
	"context"
	"errors"
	"fmt"
	"sync"
	"testing"
	"time"
)

func TestCIWorkspaces_GroupDescendantsShareOwnershipAndFairDispatch(t *testing.T) {
	st := newTestStore(t)
	ctx := context.Background()
	owner, err := st.CreateUser(ctx, "alice", "alice@example.test", "forgedtest1234", false)
	if err != nil {
		t.Fatal(err)
	}
	org, err := st.CreateOrg(ctx, "group", "", owner)
	if err != nil {
		t.Fatal(err)
	}
	subgroup, err := st.CreateSubgroup(ctx, org.ID, "subgroup", "", owner)
	if err != nil {
		t.Fatal(err)
	}
	deep, err := st.CreateSubgroup(ctx, subgroup.ID, "team", "", owner)
	if err != nil {
		t.Fatal(err)
	}
	firstRepo, err := st.CreateRepoInOrg(ctx, owner, org.ID, "root-project", "", true)
	if err != nil {
		t.Fatal(err)
	}
	secondRepo, err := st.CreateRepoInOrg(ctx, owner, deep.ID, "nested-project", "", true)
	if err != nil {
		t.Fatal(err)
	}
	personalRepo, err := st.CreateRepo(ctx, owner, "personal-project", "", true)
	if err != nil {
		t.Fatal(err)
	}
	tenant := func(repoID int64, want string) {
		t.Helper()
		workspace, err := st.GetRepoWorkspace(ctx, repoID)
		if err != nil || workspace.ID != want {
			t.Fatalf("repository %d workspace = %+v, %v; want %q", repoID, workspace, err, want)
		}
	}
	groupKey := fmt.Sprintf("org:%d", org.ID)
	personalKey := fmt.Sprintf("personal:%d", owner)
	tenant(firstRepo, groupKey)
	tenant(secondRepo, groupKey)
	tenant(personalRepo, personalKey)

	queue := func(repoID int64) int64 {
		t.Helper()
		id, err := st.CreateQueuedPipeline(ctx, Pipeline{
			RepoID: repoID, CommitSHA: "sha", Ref: "main", Workflow: "ci.yml", Trigger: "push",
		}, []PendingPipelineJob{{Name: "build", Image: "alpine"}})
		if err != nil {
			t.Fatal(err)
		}
		return id
	}
	expectedGroup := []int64{queue(firstRepo), queue(secondRepo), queue(firstRepo), queue(secondRepo), queue(firstRepo)}
	expectedPersonal := queue(personalRepo)
	now := time.Now()
	claim := func(token string, want int64) {
		t.Helper()
		id, err := st.ClaimPipelineDispatch(ctx, token, now, time.Minute)
		if err != nil || id != want {
			t.Fatalf("claim %q = %d, %v; want %d", token, id, err, want)
		}
	}
	claim("group0", expectedGroup[0])
	claim("personal", expectedPersonal)
	claim("group1", expectedGroup[1])
	claim("group2", expectedGroup[2])
	claim("group3", expectedGroup[3])
	claim("group4-held", 0)
	if err := st.UpdatePipelineStatus(ctx, expectedGroup[0], "success"); err != nil {
		t.Fatal(err)
	}
	if err := st.ReleasePipelineDispatch(ctx, expectedGroup[0], "group0", false); err != nil {
		t.Fatal(err)
	}
	claim("group4", expectedGroup[4])

	if err := st.TransferRepo(ctx, secondRepo, owner, nil); !errors.Is(err, ErrRepoWorkspaceBusy) {
		t.Fatalf("transfer with active jobs = %v, expected workspace conflict", err)
	}
	for _, id := range []int64{expectedGroup[1], expectedGroup[3]} {
		if err := st.CancelPipeline(ctx, id); err != nil {
			t.Fatal(err)
		}
	}
	if err := st.TransferRepo(ctx, secondRepo, owner, nil); err != nil {
		t.Fatal(err)
	}
	tenant(secondRepo, personalKey)
}

func TestCIWorkspaces_ParallelClaimsRespectTenantLimit(t *testing.T) {
	st := newTestStore(t)
	ctx := context.Background()
	owner, err := st.CreateUser(ctx, "alice", "alice@example.test", "forgedtest1234", false)
	if err != nil {
		t.Fatal(err)
	}
	const workers = 8
	for i := range workers {
		repo, err := st.CreateRepo(ctx, owner, fmt.Sprintf("project-%d", i), "", true)
		if err != nil {
			t.Fatal(err)
		}
		if _, err := st.CreateQueuedPipeline(ctx, Pipeline{
			RepoID: repo, CommitSHA: "sha", Ref: "main", Workflow: "ci.yml", Trigger: "push",
		}, []PendingPipelineJob{{Name: "test"}}); err != nil {
			t.Fatal(err)
		}
	}
	type claim struct {
		pipelineID int64
		err        error
	}
	results := make(chan claim, workers)
	var ran sync.WaitGroup
	for i := range workers {
		ran.Go(func() {
			id, err := st.ClaimPipelineDispatch(ctx, fmt.Sprintf("worker-%d", i), time.Now(), time.Minute)
			results <- claim{id, err}
		})
	}
	ran.Wait()
	close(results)
	active := 0
	for result := range results {
		if result.err != nil {
			t.Fatal(result.err)
		}
		if result.pipelineID != 0 {
			active++
		}
	}
	// PostgreSQL skips temporarily locked workspaces, so some concurrent
	// callers legitimately find no work even before the limit is reached.
	for {
		id, err := st.ClaimPipelineDispatch(ctx, fmt.Sprintf("retry-%d", active), time.Now(), time.Minute)
		if err != nil {
			t.Fatal(err)
		}
		if id == 0 {
			break
		}
		active++
	}
	if active != 4 {
		t.Fatalf("active workspace leases = %d, want 4", active)
	}
}

func TestCIWorkspaces_ExpiredControllerRetainsOneRecoverySlot(t *testing.T) {
	st := newTestStore(t)
	ctx := t.Context()
	owner, err := st.CreateUser(ctx, "recover", "recover@example.test", "forgedtest1234", false)
	if err != nil {
		t.Fatal(err)
	}
	repo, err := st.CreateRepo(ctx, owner, "project", "", true)
	if err != nil {
		t.Fatal(err)
	}
	waiting, err := st.CreatePipeline(ctx, repo, "sha", "main", "ci.yml", "push")
	if err != nil {
		t.Fatal(err)
	}
	recover, err := st.CreateQueuedPipeline(ctx, Pipeline{
		RepoID: repo, CommitSHA: "sha", Ref: "main", Workflow: "ci.yml", Trigger: "push",
	}, []PendingPipelineJob{{Name: "test"}})
	if err != nil {
		t.Fatal(err)
	}
	if _, err := st.DB().ExecContext(ctx, `UPDATE ci_workspace_dispatch SET pipeline_limit = 1`); err != nil {
		t.Fatal(err)
	}
	now := time.Now()
	claim := func(token string, at time.Time, want int64) {
		t.Helper()
		id, err := st.ClaimPipelineDispatch(ctx, token, at, time.Minute)
		if err != nil || id != want {
			t.Fatalf("claim %q = %d, %v; want %d", token, id, err, want)
		}
	}
	claim("original", now, recover)
	if err := st.RequestPipelineDispatch(ctx, waiting.ID); err != nil {
		t.Fatal(err)
	}
	claim("recover", now.Add(2*time.Minute), recover)
	if err := st.ReleasePipelineDispatch(ctx, recover, "recover", false); err != nil {
		t.Fatal(err)
	}
	claim("next", now.Add(2*time.Minute), waiting.ID)
}

func TestCIWorkspaces_ExternalRunnerSharesCapacityFairly(t *testing.T) {
	st := newTestStore(t)
	ctx := context.Background()
	queue := func(username string, count int) []int64 {
		t.Helper()
		user, err := st.CreateUser(ctx, username, username+"@example.test", "forgedtest1234", false)
		if err != nil {
			t.Fatal(err)
		}
		repo, err := st.CreateRepo(ctx, user, "project", "", true)
		if err != nil {
			t.Fatal(err)
		}
		pipeline, err := st.CreatePipeline(ctx, repo, "sha", "main", "ci.yml", "push")
		if err != nil {
			t.Fatal(err)
		}
		workspace, err := st.GetRepoWorkspace(ctx, repo)
		if err != nil {
			t.Fatal(err)
		}
		if _, err := st.DB().ExecContext(ctx, `UPDATE ci_workspace_dispatch SET runner_job_limit = 2 WHERE workspace_id = ?`, workspace.ID); err != nil {
			t.Fatal(err)
		}
		var jobs []int64
		for i := range count {
			id, err := st.CreateJobFull(ctx, pipeline.ID, fmt.Sprintf("test-%d", i), "alpine", "", "", "linux")
			if err != nil {
				t.Fatal(err)
			}
			if err := st.QueueJobForExternalRunner(ctx, id); err != nil {
				t.Fatal(err)
			}
			jobs = append(jobs, id)
		}
		return jobs
	}
	alice := queue("alice", 12)
	bob := queue("bob", 1)
	runner, _, err := st.CreateRunner(ctx, RunnerScope{}, "runner", []string{"linux"})
	if err != nil {
		t.Fatal(err)
	}
	claim := func(want int64) *ClaimedJob {
		t.Helper()
		job, err := st.ClaimNextJobForRunner(ctx, runner.ID)
		if err != nil || (want == 0 && job != nil) || (want > 0 && (job == nil || job.JobID != want)) {
			t.Fatalf("claim = %+v, %v; want job %d", job, err, want)
		}
		return job
	}
	first := claim(alice[0])
	claim(bob[0])
	second := claim(alice[1])
	claim(0)
	if err := st.CompleteExternalJob(ctx, runner.ID, first.JobID, first.JobToken, "success", 0); err != nil {
		t.Fatal(err)
	}
	third := claim(alice[2])
	if _, err := st.DB().ExecContext(ctx, `UPDATE jobs SET runner_lease_until = 0 WHERE id = ?`, second.JobID); err != nil {
		t.Fatal(err)
	}
	claim(0)
	if err := st.ExpireRunnerLeases(ctx, time.Now()); err != nil {
		t.Fatal(err)
	}
	claim(alice[3])
	if err := st.CompleteExternalJob(ctx, runner.ID, third.JobID, third.JobToken, "success", 0); err != nil {
		t.Fatal(err)
	}
	const workers = 8
	type outcome struct {
		job *ClaimedJob
		err error
	}
	results := make(chan outcome, workers)
	var ran sync.WaitGroup
	for range workers {
		ran.Go(func() {
			job, err := st.ClaimNextJobForRunner(ctx, runner.ID)
			results <- outcome{job, err}
		})
	}
	ran.Wait()
	close(results)
	var claimed []int64
	for result := range results {
		if result.err != nil {
			t.Fatal(result.err)
		}
		if result.job != nil {
			claimed = append(claimed, result.job.JobID)
		}
	}
	if len(claimed) != 1 || claimed[0] != alice[4] {
		t.Fatalf("parallel claims = %v, want one available slot with job %d", claimed, alice[4])
	}
	claim(0)
}

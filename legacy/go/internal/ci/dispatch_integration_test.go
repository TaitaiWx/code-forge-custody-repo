package ci

import (
	"context"
	"fmt"
	"path/filepath"
	"sync/atomic"
	"testing"
	"time"

	gitsvc "github.com/fengwenxuan/forged/internal/git"
	"github.com/fengwenxuan/forged/internal/store"
	"github.com/fengwenxuan/forged/internal/store/storetest"
)

func newDispatchFixture(t *testing.T) (*store.Store, *store.Repo, *fakeGit) {
	t.Helper()
	path := filepath.Join(t.TempDir(), "forged.db")
	storetest.WriteMigrated(t, path)
	st, err := store.Open(path)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = st.Close() })
	ctx := context.Background()
	uid, err := st.CreateUser(ctx, "alice", "alice@example.test", "forgedtest1234", false)
	if err != nil {
		t.Fatal(err)
	}
	repoID, err := st.CreateRepo(ctx, uid, "project", "", true)
	if err != nil {
		t.Fatal(err)
	}
	repo, err := st.GetRepoByID(ctx, repoID)
	if err != nil {
		t.Fatal(err)
	}
	return st, repo, newFakeGit()
}

func TestDurableDispatch_DrainsMoreThan64AcrossEngineRecreation(t *testing.T) {
	st, repo, git := newDispatchFixture(t)
	ctx := context.Background()
	const workflowPath = ".forge/workflow.yaml"
	git.addBlob(repo.OwnerUsername, repo.Name, "sha", workflowPath, oneStepSuccess)
	old := New(Deps{Store: st, Git: git, WorkDir: t.TempDir()})
	const count = 80
	for i := 0; i < count; i++ {
		if _, err := old.TriggerPush(ctx, repo, "refs/heads/main", "sha"); err != nil {
			t.Fatal(err)
		}
	}

	done := make(chan int64, count)
	engine := New(Deps{
		Store: st, Git: git, WorkDir: t.TempDir(), Workers: 4,
		OnPipelineComplete: func(_ context.Context, pid int64, status string) {
			if status == "success" {
				done <- pid
			}
		},
	})
	engine.preparePipelineWorkspace = func(_ context.Context, _, dir, _, path string) error {
		return installWorkflow(dir, path, oneStepSuccess)
	}
	engine.runStepFn = func(context.Context, int64, string, string, string, map[string]string, string) int { return 0 }
	engine.Start()
	defer engine.Stop()

	timedOut := time.After(8 * time.Second)
	completed := map[int64]bool{}
	for len(completed) < count {
		select {
		case id := <-done:
			if completed[id] {
				t.Fatalf("pipeline %d completed twice", id)
			}
			completed[id] = true
		case <-timedOut:
			t.Fatalf("completed %d of %d accepted pipelines after recreating the worker", len(completed), count)
		}
	}
}

const manualDependentWorkflow = `name: delivery
on: push
jobs:
  release:
    image: alpine
    when: manual
    steps:
      - run: echo release
  verify:
    image: alpine
    needs: release
    steps:
      - run: echo verify
`

func TestDurableDispatch_ManualResumeKeepsDependentJobsPending(t *testing.T) {
	st, repo, git := newDispatchFixture(t)
	ctx := context.Background()
	git.addBlob(repo.OwnerUsername, repo.Name, "sha", ".forge/workflow.yaml", manualDependentWorkflow)
	engine := New(Deps{Store: st, Git: git, WorkDir: t.TempDir()})
	engine.preparePipelineWorkspace = func(_ context.Context, _, dir, _, path string) error {
		return installWorkflow(dir, path, manualDependentWorkflow)
	}
	engine.runStepFn = func(context.Context, int64, string, string, string, map[string]string, string) int { return 0 }
	pid, err := engine.TriggerPush(ctx, repo, "refs/heads/main", "sha")
	if err != nil {
		t.Fatal(err)
	}
	engine.Start()
	defer engine.Stop()
	waitForPipelineStatus(t, st, pid, "awaiting_approval")
	jobs, err := st.ListJobs(ctx, pid)
	if err != nil {
		t.Fatal(err)
	}
	var releaseID int64
	for _, job := range jobs {
		if job.Name == "release" && job.Status == "manual_pending" {
			releaseID = job.ID
		}
		if job.Name == "verify" && job.Status != "pending" {
			t.Errorf("dependent job before approval = %s, want pending", job.Status)
		}
	}
	if releaseID == 0 {
		t.Fatal("release not waiting for approval")
	}
	if err := st.TriggerManualJob(ctx, releaseID); err != nil {
		t.Fatal(err)
	}
	waitForPipelineStatus(t, st, pid, "success")
}

func TestDurableDispatch_InterruptedCommandFailsWithoutRerunning(t *testing.T) {
	st, repo, git := newDispatchFixture(t)
	ctx := context.Background()
	git.addBlob(repo.OwnerUsername, repo.Name, "sha", ".forge/workflow.yaml", oneStepSuccess)
	engine := New(Deps{Store: st, Git: git, WorkDir: t.TempDir()})
	pid, err := engine.TriggerPush(ctx, repo, "main", "sha")
	if err != nil {
		t.Fatal(err)
	}
	id, err := st.ClaimPipelineDispatch(ctx, "crashed", time.Now().Add(-time.Minute), time.Second)
	if err != nil || id != pid {
		t.Fatalf("prepare expired lease, claim = %d, %v", id, err)
	}
	jobs, err := st.ListJobs(ctx, pid)
	if err != nil || len(jobs) != 1 {
		t.Fatalf("jobs=%v err=%v", jobs, err)
	}
	if err := st.UpdatePipelineStatus(ctx, pid, "running"); err != nil {
		t.Fatal(err)
	}
	if err := st.UpdateJobStatus(ctx, jobs[0].ID, "running", 0); err != nil {
		t.Fatal(err)
	}
	engine.preparePipelineWorkspace = func(_ context.Context, _, dir, _, path string) error {
		return installWorkflow(dir, path, oneStepSuccess)
	}
	var ran atomic.Bool
	engine.runStepFn = func(context.Context, int64, string, string, string, map[string]string, string) int {
		ran.Store(true)
		return 0
	}
	engine.Start()
	defer engine.Stop()
	waitForPipelineStatus(t, st, pid, "failure")
	if ran.Load() {
		t.Fatal("an interrupted command was executed again")
	}
	job, err := st.GetJob(ctx, jobs[0].ID)
	if err != nil || job.Status != "failure" {
		t.Fatalf("interrupted job: %+v err=%v", job, err)
	}
}

func TestDurableDispatch_RequiresEnvironmentApprovalBeforeExternalClaim(t *testing.T) {
	st, repo, git := newDispatchFixture(t)
	ctx := context.Background()
	const workflow = `name: deploy
on: push
jobs:
  rollout:
    runs-on: linux
    environment: production
    steps:
      - run: echo rollout
`
	const sha = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
	git.addBlob(repo.OwnerUsername, repo.Name, sha, ".forge/workflow.yaml", workflow)
	if _, err := st.UpsertEnvironment(ctx, store.Environment{
		RepoID: repo.ID, Name: "production", BranchPattern: "main", RequireApproval: true,
	}); err != nil {
		t.Fatal(err)
	}
	runner, _, err := st.CreateRunner(ctx, store.RunnerScope{RepoID: &repo.ID}, "worker", []string{"linux"})
	if err != nil {
		t.Fatal(err)
	}
	engine := New(Deps{Store: st, Git: git, WorkDir: t.TempDir(), RequireExternalRunner: true})
	engine.preparePipelineWorkspace = func(_ context.Context, _, dir, _, path string) error {
		return installWorkflow(dir, path, workflow)
	}
	var ranLocally atomic.Bool
	engine.runStepFn = func(context.Context, int64, string, string, string, map[string]string, string) int {
		ranLocally.Store(true)
		return 0
	}
	pid, err := engine.TriggerPush(ctx, repo, "main", sha)
	if err != nil {
		t.Fatal(err)
	}
	engine.Start()
	defer engine.Stop()
	waitForPipelineStatus(t, st, pid, "awaiting_approval")
	job, err := st.ClaimNextJobForRunner(ctx, runner.ID)
	if err != nil || job != nil {
		t.Fatalf("job available before approval: %+v err=%v", job, err)
	}
	deployments, err := st.ListDeploymentsByPipeline(ctx, pid)
	if err != nil || len(deployments) != 1 {
		t.Fatalf("deployments=%v err=%v", deployments, err)
	}
	if err := st.ApproveDeployment(ctx, repo.ID, deployments[0].ID, repo.OwnerID, repo.OwnerUsername); err != nil {
		t.Fatal(err)
	}
	deadline := time.Now().Add(3 * time.Second)
	for job == nil && time.Now().Before(deadline) {
		job, err = st.ClaimNextJobForRunner(ctx, runner.ID)
		if err != nil {
			t.Fatal(err)
		}
		if job == nil {
			time.Sleep(10 * time.Millisecond)
		}
	}
	if job == nil || job.PipelineID != pid || ranLocally.Load() {
		t.Fatalf("approved job=%+v ran locally=%v", job, ranLocally.Load())
	}
}

func TestDurableDispatch_SchedulesEachMatchingWorkflowOnce(t *testing.T) {
	st, repo, git := newDispatchFixture(t)
	ctx := context.Background()
	const sha = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
	const workflow = `name: nightly
on:
  schedule:
    - cron: '0 * * * *'
    - cron: '*/15 * * * *'
jobs:
  build:
    steps:
      - run: echo scheduled
`
	git.branches[repo.OwnerUsername+"/"+repo.Name] = []gitsvc.Branch{{Name: "main", Commit: sha}}
	git.addWorkflowsDir(repo.OwnerUsername, repo.Name, sha, "one.yml", "two.yml")
	git.addBlob(repo.OwnerUsername, repo.Name, sha, ".github/workflows/one.yml", workflow)
	git.addBlob(repo.OwnerUsername, repo.Name, sha, ".github/workflows/two.yml", workflow)
	engine := New(Deps{Store: st, Git: git, WorkDir: t.TempDir()})
	minute := time.Date(2026, 12, 5, 12, 0, 0, 0, time.UTC)
	engine.checkRepoSchedule(ctx, repo, minute)
	engine.checkRepoSchedule(ctx, repo, minute.Add(time.Second))
	engine.checkRepoSchedule(ctx, repo, minute.Add(time.Minute))
	pipelines, err := st.ListPipelines(ctx, repo.ID, 10)
	if err != nil || len(pipelines) != 2 {
		t.Fatalf("scheduled %d pipelines, want two distinct workflow files; err=%v", len(pipelines), err)
	}
	if pipelines[0].Workflow == pipelines[1].Workflow {
		t.Fatalf("same workflow was duplicated: %s", pipelines[0].Workflow)
	}
}

func waitForPipelineStatus(t *testing.T, st *store.Store, id int64, want string) {
	t.Helper()
	ctx, cancel := context.WithTimeout(context.Background(), 3*time.Second)
	defer cancel()
	ticker := time.NewTicker(10 * time.Millisecond)
	defer ticker.Stop()
	var status string
	for {
		pipeline, err := st.GetPipeline(ctx, id)
		if err == nil {
			status = pipeline.Status
			if status == want {
				return
			}
		}
		select {
		case <-ctx.Done():
			t.Fatal(fmt.Sprintf("pipeline %d status = %q, want %q", id, status, want))
		case <-ticker.C:
		}
	}
}

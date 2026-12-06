package store

import (
	"errors"
	"testing"
	"time"
)

func TestRunnerLeasePersistsAndExpires(t *testing.T) {
	st := newTestStore(t)
	ctx := t.Context()
	jobID, pipelineID := seedJobWithLabels(t, st, ctx, "self-hosted")
	worker, _, err := st.CreateRunner(ctx, RunnerScope{}, "lease-runner", []string{"self-hosted"})
	if err != nil {
		t.Fatal(err)
	}
	claim, err := st.ClaimNextJobForRunner(ctx, worker.ID)
	if err != nil || claim == nil {
		t.Fatalf("claim: %v", err)
	}
	if _, err := st.CheckRunnerLease(ctx, worker.ID, jobID, claim.JobToken); err != nil {
		t.Fatal(err)
	}
	if err := st.RenewRunnerLease(ctx, worker.ID, jobID, claim.JobToken); err != nil {
		t.Fatal(err)
	}
	if err := st.ExpireRunnerLeases(ctx, time.Now().Add(2*RunnerJobLease)); err != nil {
		t.Fatal(err)
	}
	if _, err := st.CheckRunnerLease(ctx, worker.ID, jobID, claim.JobToken); !errors.Is(err, ErrNotFound) {
		t.Fatalf("ended claim should be unavailable, got %v", err)
	}
	job, err := st.GetJob(ctx, jobID)
	if err != nil || job.Status != "failure" {
		t.Fatalf("expired job: %+v, %v", job, err)
	}
	var ready int
	if err := st.DB().QueryRowContext(ctx, "SELECT dispatch_ready FROM pipelines WHERE id = ?", pipelineID).Scan(&ready); err != nil || ready != 1 {
		t.Fatalf("expired job must wake pipeline, got %d, %v", ready, err)
	}
}

func TestRunnerCompletionClosesAttachedScriptDeployment(t *testing.T) {
	st := newTestStore(t)
	ctx := t.Context()
	uid, err := st.CreateUser(ctx, "deployer", "deployer@example.test", "password1234", false)
	if err != nil {
		t.Fatal(err)
	}
	repoID, err := st.CreateRepo(ctx, uid, "project", "", true)
	if err != nil {
		t.Fatal(err)
	}
	env, err := st.UpsertEnvironment(ctx, Environment{RepoID: repoID, Name: "test"})
	if err != nil {
		t.Fatal(err)
	}
	pipeline, err := st.CreatePipeline(ctx, repoID, "revision", "main", "deploy.yml", "push")
	if err != nil {
		t.Fatal(err)
	}
	deployment, err := st.CreateDeployment(ctx, Deployment{
		RepoID: repoID, EnvironmentID: env.ID, EnvironmentName: env.Name,
		CommitSHA: "revision", Branch: "main", State: "in_progress", PipelineID: pipeline.ID,
	})
	if err != nil {
		t.Fatal(err)
	}
	jobID, err := st.CreateJobFull(ctx, pipeline.ID, "deploy", "alpine", "", "", "self-hosted")
	if err != nil {
		t.Fatal(err)
	}
	if err := st.QueueJobForExternalRunner(ctx, jobID, deployment.ID); err != nil {
		t.Fatal(err)
	}
	worker, _, err := st.CreateRunner(ctx, RunnerScope{RepoID: &repoID}, "deployer", []string{"self-hosted"})
	if err != nil {
		t.Fatal(err)
	}
	job, err := st.ClaimNextJobForRunner(ctx, worker.ID)
	if err != nil || job == nil {
		t.Fatalf("claim: %v", err)
	}
	if err := st.CompleteExternalJob(ctx, worker.ID, jobID, job.JobToken, "success", 0); err != nil {
		t.Fatal(err)
	}
	result, err := st.GetDeployment(ctx, deployment.ID)
	if err != nil || result.State != "success" || result.FinishedAt.IsZero() {
		t.Fatalf("deployment after runner finished: %+v, %v", result, err)
	}
}

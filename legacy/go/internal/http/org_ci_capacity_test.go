package http

import (
	"net/http"
	"net/url"
	"os"
	"testing"
	"time"

	"github.com/fengwenxuan/forged/internal/store"
)

func TestOrgCICapacity_EnforcesWorkspaceLimits(t *testing.T) {
	ctx := t.Context()
	h := newTestHarnessWithDSN(t, os.Getenv("FORGED_TEST_CI_CAPACITY_POSTGRES_URL"))
	const password = "forgedtest1234"
	h.createUser("operator", password, true)
	alphaID := h.createUser("alice", password, false)
	betaID := h.createUser("bob", password, false)
	operator, alice, bob := h.loginAs("operator", password), h.loginAs("alice", password), h.loginAs("bob", password)
	alpha, err := h.store.CreateOrg(ctx, "alpha", "", alphaID)
	if err != nil {
		t.Fatal(err)
	}
	beta, err := h.store.CreateOrg(ctx, "beta", "", betaID)
	if err != nil {
		t.Fatal(err)
	}
	squad, err := h.store.CreateSubgroup(ctx, alpha.ID, "squad", "", betaID)
	if err != nil {
		t.Fatal(err)
	}
	path := func(name string) string { return "/api/orgs/" + url.PathEscape(name) + "/ci-capacity" }
	type snapshot struct {
		PipelineLimit     int `json:"pipeline_limit"`
		RunnerJobLimit    int `json:"runner_job_limit"`
		ReservedPipelines int `json:"reserved_pipelines"`
		QueuedPipelines   int `json:"queued_pipelines"`
		RunningRunnerJobs int `json:"running_runner_jobs"`
		QueuedRunnerJobs  int `json:"queued_runner_jobs"`
	}
	capacity := func(name string, viewer *session, want snapshot) {
		t.Helper()
		var got snapshot
		if code := h.reqJSON(http.MethodGet, path(name), viewer, nil, &got); code != 200 || got != want {
			t.Fatalf("%s capacity = HTTP %d %+v, want %+v", name, code, got, want)
		}
	}
	limits := map[string]int{"pipeline_limit": 1, "runner_job_limit": 1}
	check := func(method, name string, viewer *session, body any, want int) {
		t.Helper()
		code, response := h.req(method, path(name), viewer, body)
		if code != want {
			t.Fatalf("%s %s = HTTP %d %s, want %d", method, name, code, response, want)
		}
	}
	check(http.MethodGet, alpha.Name, nil, nil, 401)
	check(http.MethodGet, alpha.Name, bob, nil, 403)
	check(http.MethodGet, squad.Name, bob, nil, 404)
	check(http.MethodPut, alpha.Name, alice, limits, 403)
	check(http.MethodPut, squad.Name, operator, limits, 404)
	check(http.MethodPut, alpha.Name, operator, map[string]int{"pipeline_limit": 0, "runner_job_limit": 1}, 400)
	capacity(alpha.Name, alice, snapshot{PipelineLimit: 4, RunnerJobLimit: 16})
	check(http.MethodPut, alpha.Name, operator, limits, 204)
	capacity(alpha.Name, alice, snapshot{PipelineLimit: 1, RunnerJobLimit: 1})
	capacity(beta.Name, bob, snapshot{PipelineLimit: 4, RunnerJobLimit: 16})

	queue := func(ownerID, orgID int64, name string) (pipeline, runnerJob int64) {
		t.Helper()
		repo, err := h.store.CreateRepoInOrg(ctx, ownerID, orgID, name, "", true)
		if err != nil {
			t.Fatal(err)
		}
		pipeline, err = h.store.CreateQueuedPipeline(ctx, store.Pipeline{RepoID: repo, Workflow: "ci.yml", Trigger: "push"},
			[]store.PendingPipelineJob{{Name: "build", Labels: "linux"}})
		if err != nil {
			t.Fatal(err)
		}
		jobs, err := h.store.ListJobs(ctx, pipeline)
		if err != nil || len(jobs) != 1 {
			t.Fatalf("jobs = %v %v", jobs, err)
		}
		if err := h.store.QueueJobForExternalRunner(ctx, jobs[0].ID); err != nil {
			t.Fatal(err)
		}
		return pipeline, jobs[0].ID
	}
	nestedPipeline, nestedJob := queue(betaID, squad.ID, "subgroup-project")
	rootPipeline, rootJob := queue(alphaID, alpha.ID, "root-project")
	betaPipeline, betaJob := queue(betaID, beta.ID, "beta-project")
	claimPipeline := func(token string, want int64) {
		t.Helper()
		got, err := h.store.ClaimPipelineDispatch(ctx, token, time.Now(), time.Minute)
		if err != nil || got != want {
			t.Fatalf("claim pipeline = %d %v, want %d", got, err, want)
		}
	}
	claimPipeline("nested", nestedPipeline)
	claimPipeline("beta", betaPipeline)
	claimPipeline("alpha-at-limit", 0)
	claimNextJob := func(runnerID, want int64) *store.ClaimedJob {
		t.Helper()
		job, err := h.store.ClaimNextJobForRunner(ctx, runnerID)
		if err != nil || (want == 0 && job != nil) || (want > 0 && (job == nil || job.JobID != want)) {
			t.Fatalf("runner claim = %+v %v, want %d", job, err, want)
		}
		return job
	}
	runner, _, err := h.store.CreateRunner(ctx, store.RunnerScope{}, "test-pool", []string{"linux"})
	if err != nil {
		t.Fatal(err)
	}
	claimNextJob(runner.ID, nestedJob)
	claimNextJob(runner.ID, betaJob)
	claimNextJob(runner.ID, 0)
	capacity(alpha.Name, alice, snapshot{1, 1, 1, 1, 1, 1})
	capacity(beta.Name, bob, snapshot{4, 16, 1, 0, 1, 0})
	check(http.MethodPut, alpha.Name, operator, map[string]int{"pipeline_limit": 2, "runner_job_limit": 2}, 204)
	claimPipeline("alpha-higher-limit", rootPipeline)
	claimNextJob(runner.ID, rootJob)
	capacity(alpha.Name, alice, snapshot{2, 2, 2, 0, 2, 0})
	check(http.MethodPut, alpha.Name, operator, limits, 204)
	capacity(alpha.Name, alice, snapshot{1, 1, 2, 0, 2, 0})

	events, err := h.store.ListAuditEvents(ctx, store.AuditFilter{Action: "org.ci_capacity.update"})
	if err != nil || len(events) != 3 {
		t.Fatalf("successful changes should be audited, got %v (%v)", events, err)
	}
}

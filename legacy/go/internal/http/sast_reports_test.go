package http

import (
	"encoding/json"
	"fmt"
	"net/http"
	"net/http/httptest"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/fengwenxuan/forged/internal/ci"
	gitsvc "github.com/fengwenxuan/forged/internal/git"
	"github.com/fengwenxuan/forged/internal/sastreport"
	"github.com/fengwenxuan/forged/internal/store"
	"github.com/fengwenxuan/forged/internal/store/storetest"
)

func TestSASTReportsControlMergeQueue(t *testing.T) {
	h := newTestHarnessWithDSN(t, storetest.PostgresSchema(t, os.Getenv("FORGED_TEST_CI_CAPACITY_POSTGRES_URL")))
	ctx := t.Context()
	const owner, name, password = "sast-owner", "sast-fixture", "sast-test-password"
	const api, workflowPath = "/api/repos/" + owner + "/" + name, ".forge/workflow.yaml"
	const queue = api + "/merge-queue"
	const workflow = `jobs:
  static-scan:
    runs-on: [self-hosted]
    strategy:
      matrix:
        scope: [server, client]
    steps:
      - run: echo validated
`
	h.createUser(owner, password, false)
	h.createUser("sast-reader", password, false)
	sess := h.loginAs(owner, password)
	reader := h.loginAs("sast-reader", password)
	request := func(method, route string, data any, want int) []byte {
		t.Helper()
		status, body := h.req(method, route, sess, data)
		if status != want {
			t.Fatalf("%s %s = %d %s, want %d", method, route, status, body, want)
		}
		return body
	}
	request(http.MethodPost, "/api/repos", map[string]any{"name": name, "is_private": false}, 201)
	repo, err := h.store.GetRepo(ctx, owner, name)
	if err != nil {
		t.Fatal(err)
	}
	base, err := h.h.Git.InitFirstCommit(owner, name, "main", workflowPath, workflow, "Fixture", "dev@example.test", "validation")
	if err != nil {
		t.Fatal(err)
	}
	cmd := exec.CommandContext(ctx, "git", "--git-dir", h.h.Git.Path(owner, name), "update-ref", "refs/heads/proposal", base)
	if out, err := cmd.CombinedOutput(); err != nil {
		t.Fatalf("create proposal: %v %s", err, out)
	}
	if _, err := h.h.Git.FileEdit(owner, name, "proposal", "README.md", "proposal\n", "Fixture", "dev@example.test", "proposal"); err != nil {
		t.Fatal(err)
	}
	h.h.PushJournal, err = gitsvc.NewPushJournal(filepath.Join(h.h.DataDir, "repos"), "")
	if err != nil {
		t.Fatal(err)
	}
	h.h.CI = ci.New(ci.Deps{Store: h.store, Git: h.h.Git, WorkDir: filepath.Join(h.h.DataDir, "ci")})
	request(http.MethodPut, queue, map[string]string{"branch": "main", "workflow": workflowPath, "sast_scan_job": "unknown"}, 400)
	request(http.MethodPut, queue, map[string]string{"branch": "main", "workflow": workflowPath, "sast_scan_job": "static-scan"}, 200)
	if saved := request(http.MethodPut, queue, map[string]string{"branch": "main", "workflow": workflowPath}, 200); !strings.Contains(string(saved), `"sast_scan_job":"static-scan"`) {
		t.Fatalf("an older client cleared the gate: %s", saved)
	}
	request(http.MethodPost, api+"/pulls", map[string]string{"title": "proposal", "source_branch": "proposal", "target_branch": "main"}, 201)
	runner, _, err := h.store.CreateRunner(ctx, store.RunnerScope{RepoID: &repo.ID}, "sast-runner", []string{"self-hosted"})
	if err != nil {
		t.Fatal(err)
	}
	upload := func(token, report string, want int) {
		t.Helper()
		req := httptest.NewRequest(http.MethodPut, "/api/ci/sast-report", strings.NewReader(report))
		if token != "" {
			req.Header.Set("Authorization", "Bearer "+token)
		}
		w := httptest.NewRecorder()
		h.h.ServeHTTP(w, req)
		if w.Code != want {
			t.Fatalf("upload = %d %s, want %d", w.Code, w.Body, want)
		}
	}
	const clean = `{"version":"1.187.0","paths":{"scanned":["app.go"]},"errors":[],"results":[]}`
	const incomplete = `{"version":"1.187.0","paths":{"scanned":["app.go"]},"errors":[{"message":"parsing skipped"}],"results":[]}`
	const withFinding = `{"version":"1.187.0","paths":{"scanned":["app.go"]},"errors":[],"results":[{"check_id":"fixture.marker","path":"app.go","start":{"line":4},"extra":{"severity":"WARNING","message":"raw source marker","lines":"raw source marker","metadata":{"url":"https://private.example.test"}}}]}`
	upload("", clean, 403)
	upload("invalid-job-token", clean, 401)
	process := func() {
		t.Helper()
		if err := h.h.pulls.ProcessMergeQueue(ctx); err != nil {
			t.Fatal(err)
		}
	}
	for _, tc := range []struct {
		name, otherReport, pipelineStatus, reason, outcome string
	}{
		{"missing variant", "", "success", "required SAST report is missing", "failed"},
		{"scanner error", incomplete, "success", "required SAST scan did not produce a complete, successful report", "failed"},
		{"runner failed", clean, "failure", "merge result pipeline failure", "failed"},
		{"nonzero scanner exit", clean, "success", "required SAST scan did not produce a complete, successful report", "failed"},
		{"finding", withFinding, "success", "required SAST scan found issues", "failed"},
		{"clean", clean, "success", "", "merged"},
	} {
		t.Log(tc.name)
		request(http.MethodPut, api+"/pulls/1/merge-queue", nil, 202)
		process()
		pr := string(request(http.MethodGet, api+"/pulls/1", nil, 200))
		var detail struct {
			Entry store.MergeQueueEntry `json:"merge_queue_entry"`
		}
		if err := json.Unmarshal([]byte(pr), &detail); err != nil || detail.Entry.PipelineID == 0 {
			t.Fatalf("no candidate pipeline in %s: %v", pr, err)
		}
		entry := detail.Entry
		jobs, err := h.store.ListJobs(ctx, entry.PipelineID)
		if err != nil || len(jobs) != 2 {
			t.Fatalf("candidate scan jobs = %v %v", jobs, err)
		}
		list := fmt.Sprintf("%s/pipelines/%d/sast-reports", api, entry.PipelineID)
		for i, job := range jobs {
			if err := h.store.QueueJobForExternalRunner(ctx, job.ID); err != nil {
				t.Fatal(err)
			}
			claim, err := h.store.ClaimNextJobForRunner(ctx, runner.ID, true)
			if err != nil || claim == nil || claim.JobID != job.ID || claim.CommitSHA != entry.CandidateSHA {
				t.Fatalf("scan job claim invalid: %v", err)
			}
			report, status, code := clean, "success", 0
			if i == 1 {
				report = tc.otherReport
				if tc.pipelineStatus == "failure" {
					status, code = "failure", 1
				}
				if tc.name == "nonzero scanner exit" {
					code = 1
				}
			}
			if report != "" {
				upload(claim.JobToken, `{"results":[]}`, 422)
				if i == 0 && tc.name == "missing variant" {
					upload(claim.JobToken, strings.Repeat(" ", sastreport.MaxJSONBytes+1), 413)
				}
				upload(claim.JobToken, report, 201)
				upload(claim.JobToken, report, 200)
			}
			if report == withFinding {
				upload(claim.JobToken, clean, 409)
				route := fmt.Sprintf("%s/%d", list, job.ID)
				raw := string(request(http.MethodGet, route, nil, 200))
				if !strings.Contains(raw, `"path":"app.go"`) || !strings.Contains(raw, `"finding_count":1`) ||
					strings.Contains(raw, "raw source marker") || strings.Contains(raw, "private.example.test") {
					t.Fatalf("normalized report = %s", raw)
				}
				if status, _ := h.req(http.MethodGet, route, reader, nil); status != 403 {
					t.Fatalf("SAST details were exposed to a public reader: %d", status)
				}
				if status, _ := h.req(http.MethodGet, list, nil, nil); status != 401 {
					t.Fatalf("SAST summaries were exposed to anonymous callers: %d", status)
				}
			}
			if err := h.store.CompleteExternalJob(ctx, runner.ID, claim.JobID, claim.JobToken, status, code); err != nil {
				t.Fatal(err)
			}
			upload(claim.JobToken, clean, 401)
		}
		if err := h.store.UpdatePipelineStatus(ctx, entry.PipelineID, tc.pipelineStatus); err != nil {
			t.Fatal(err)
		}
		if tc.name == "missing variant" {
			if n, err := h.store.PruneSASTReports(ctx, time.Now().Add(time.Minute)); err != nil || n != 0 {
				t.Fatalf("retention removed active queue reports: %d %v", n, err)
			}
		}
		process()
		if err := json.Unmarshal(request(http.MethodGet, api+"/pulls/1", nil, 200), &detail); err != nil ||
			detail.Entry.Status != tc.outcome || detail.Entry.Reason != tc.reason {
			t.Fatalf("queue outcome = %s %q %v, want %s %q", detail.Entry.Status, detail.Entry.Reason, err, tc.outcome, tc.reason)
		}
		want := base
		if tc.outcome == "merged" {
			want = entry.CandidateSHA
		}
		if head, err := h.h.Git.BranchCommit(owner, name, "main"); err != nil || head != want {
			t.Fatalf("target = %s %v, want %s", head, err, want)
		}
	}
	if removed, err := h.store.PruneSASTReports(ctx, time.Now().Add(time.Minute)); err != nil || removed != 11 {
		t.Fatalf("expired SAST reports removed = %d %v, want 11", removed, err)
	}
}

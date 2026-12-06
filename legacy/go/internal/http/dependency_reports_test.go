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
	"sync/atomic"
	"testing"
	"time"

	"github.com/fengwenxuan/forged/internal/ci"
	"github.com/fengwenxuan/forged/internal/depreport"
	gitsvc "github.com/fengwenxuan/forged/internal/git"
	"github.com/fengwenxuan/forged/internal/store"
	"github.com/fengwenxuan/forged/internal/store/storetest"
)

func TestDependencyReportsControlMergeQueue(t *testing.T) {
	testDependencyMergeQueue(t, false)
}

func TestDependencyRescanRefreshesExistingReports(t *testing.T) {
	testDependencyMergeQueue(t, true)
}

func testDependencyMergeQueue(t *testing.T, withRescan bool) {
	t.Helper()
	dsn := storetest.PostgresSchema(t, os.Getenv("FORGED_TEST_CI_CAPACITY_POSTGRES_URL"))
	h := newTestHarnessWithDSN(t, dsn)
	ctx := t.Context()
	var mirrorState atomic.Int32
	if withRescan {
		mirror := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
			switch mirrorState.Load() {
			case 1:
				fmt.Fprint(w, `{"results":[{}]}`)
			case 2:
				fmt.Fprint(w, `{"results":[{"vulns":[{"id":"TEST-NEW-ADVISORY"}]}]}`)
			default:
				w.WriteHeader(http.StatusServiceUnavailable)
			}
		}))
		t.Cleanup(mirror.Close)
		client, err := depreport.NewOSVClient(mirror.URL + "/v1/querybatch")
		if err != nil {
			t.Fatal(err)
		}
		h.h.DependencyRescan = client
		h.h.DependencyRescanInterval = time.Hour
	}
	h.createUser("dependency-owner", "dependency-password", false)
	sess := h.loginAs("dependency-owner", "dependency-password")
	request := func(method, route string, data any, want int) string {
		t.Helper()
		status, body := h.req(method, route, sess, data)
		if status != want {
			t.Fatalf("%s %s = %d %s, want %d", method, route, status, body, want)
		}
		return string(body)
	}
	const owner, name = "dependency-owner", "dependency-fixture"
	const api = "/api/repos/" + owner + "/" + name
	const workflowPath = ".forge/workflow.yaml"
	const workflow = "jobs:\n  dependencies:\n    runs-on: [self-hosted]\n    steps:\n      - run: echo validated\n"
	request(http.MethodPost, "/api/repos", map[string]any{"name": name, "is_private": true}, 201)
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
	pushJournal, err := gitsvc.NewPushJournal(filepath.Join(h.h.DataDir, "repos"), "")
	if err != nil {
		t.Fatal(err)
	}
	h.h.PushJournal = pushJournal
	h.h.CI = ci.New(ci.Deps{Store: h.store, Git: h.h.Git, WorkDir: filepath.Join(h.h.DataDir, "ci")})
	const queue = api + "/merge-queue"
	request(http.MethodPut, queue, map[string]string{"branch": "main", "workflow": workflowPath, "dependency_scan_job": "unknown"}, 400)
	request(http.MethodPut, queue, map[string]string{"branch": "main", "workflow": workflowPath, "dependency_scan_job": "dependencies"}, 200)
	if saved := request(http.MethodPut, queue, map[string]string{"branch": "main", "workflow": workflowPath}, 200); !strings.Contains(saved, `"dependency_scan_job":"dependencies"`) {
		t.Fatalf("an older queue update cleared the gate: %s", saved)
	}
	request(http.MethodPost, api+"/pulls", map[string]string{"title": "proposal", "source_branch": "proposal", "target_branch": "main"}, 201)
	runner, _, err := h.store.CreateRunner(ctx, store.RunnerScope{RepoID: &repo.ID}, "fixture", []string{"self-hosted"})
	if err != nil {
		t.Fatal(err)
	}
	upload := func(token, report string, want int) {
		t.Helper()
		req := httptest.NewRequest(http.MethodPut, "/api/ci/dependency-report", strings.NewReader(report))
		req.Header.Set("Content-Type", "application/json")
		if token != "" {
			req.Header.Set("Authorization", "Bearer "+token)
		}
		w := httptest.NewRecorder()
		h.h.ServeHTTP(w, req)
		if w.Code != want {
			t.Fatalf("report upload = %d %s, want %d", w.Code, w.Body, want)
		}
	}
	const clean = `{"results":[{"source":{"path":"package-lock.json"},"packages":[{"package":{"name":"fixture-lib","ecosystem":"npm","version":"1.2.3"}}]}]}`
	const vulnerable = `{"results":[{"source":{"path":"/runner/private/package-lock.json"},"packages":[{"package":{"name":"fixture-lib","ecosystem":"npm","version":"1.2.3"},"vulnerabilities":[{"id":"TEST-2026-001","details":"raw description must stay out of Forge"},{"id":"TEST-2026-001"}]}]}]}`
	upload("", clean, 403)
	upload("invalid-job-token", clean, 401)
	step := func() {
		t.Helper()
		if err := h.h.pulls.ProcessMergeQueue(ctx); err != nil {
			t.Fatal(err)
		}
	}
	var seen = map[int64]bool{}
	type scenario struct {
		name, report, outcome string
	}
	cases := []scenario{{"missing", "", "failed"}, {"vulnerable", vulnerable, "failed"}}
	if withRescan {
		cases = append(cases, scenario{"new advisory for an existing clean report", clean, "failed"})
	}
	cases = append(cases, scenario{"clean", clean, "merged"})
	for _, tc := range cases {
		t.Log(tc.name)
		request(http.MethodPut, api+"/pulls/1/merge-queue", nil, 202)
		step()
		pipelines, err := h.store.ListPipelines(ctx, repo.ID, 20)
		if err != nil {
			t.Fatal(err)
		}
		var candidate *store.Pipeline
		for _, pipe := range pipelines {
			if !seen[pipe.ID] {
				candidate = pipe
				break
			}
		}
		if candidate == nil {
			t.Fatal("no new candidate pipeline")
		}
		seen[candidate.ID] = true
		jobs, err := h.store.ListJobs(ctx, candidate.ID)
		if err != nil || len(jobs) != 1 {
			t.Fatalf("candidate scan job = %v %v", jobs, err)
		}
		if err := h.store.QueueJobForExternalRunner(ctx, jobs[0].ID); err != nil {
			t.Fatal(err)
		}
		claim, err := h.store.ClaimNextJobForRunner(ctx, runner.ID, true)
		if err != nil || claim == nil || claim.JobID != jobs[0].ID {
			t.Fatalf("scan job claim = %v %v", claim, err)
		}
		if tc.report != "" {
			upload(claim.JobToken, `{"results":[]}`, 422)
			upload(claim.JobToken, tc.report, 201)
			upload(claim.JobToken, tc.report, 200)
			if tc.name == "vulnerable" {
				upload(claim.JobToken, clean, 409)
				route := fmt.Sprintf("%s/pipelines/%d/dependency-reports/%d", api, candidate.ID, claim.JobID)
				visible := request(http.MethodGet, route, nil, 200)
				if strings.Contains(visible, "/runner/private") || strings.Contains(visible, "raw description") ||
					!strings.Contains(visible, "TEST-2026-001") || !strings.Contains(visible, `"finding_count":1`) {
					t.Fatalf("normalized dependency report = %s", visible)
				}
				if status, _ := h.req(http.MethodGet, route, nil, nil); status != 401 {
					t.Fatalf("private dependency report was visible to anonymous caller, HTTP %d", status)
				}
			}
		}
		if err := h.store.CompleteExternalJob(ctx, runner.ID, claim.JobID, claim.JobToken, "success", 0); err != nil {
			t.Fatal(err)
		}
		upload(claim.JobToken, clean, 401)
		if err := h.store.UpdatePipelineStatus(ctx, candidate.ID, "success"); err != nil {
			t.Fatal(err)
		}
		if withRescan && tc.report == clean {
			reportRoute := fmt.Sprintf("%s/pipelines/%d/dependency-reports/%d", api, candidate.ID, claim.JobID)
			readReport := func() store.DependencyReport {
				t.Helper()
				body := request(http.MethodGet, reportRoute, nil, 200)
				var got store.DependencyReport
				if strings.Contains(body, `"inventory"`) || json.Unmarshal([]byte(body), &got) != nil || got.Rescan == nil || got.FindingCount != 0 {
					t.Fatalf("rescan changed the CI report or disclosed the inventory: %s", body)
				}
				return got
			}
			run := func(state int32, want string) store.DependencyReport {
				t.Helper()
				mirrorState.Store(state)
				if err := h.h.pipelines.ProcessDependencyRescan(ctx); err != nil {
					t.Fatal(err)
				}
				result := readReport()
				if result.Rescan.Status != want {
					t.Fatalf("rescan status = %q, want %q", result.Rescan.Status, want)
				}
				return result
			}
			checkWaiting := func() {
				t.Helper()
				step()
				if pr := request(http.MethodGet, api+"/pulls/1", nil, 200); !strings.Contains(pr, `"status":"checking"`) {
					t.Fatalf("merge did not wait for the rescan: %s", pr)
				}
			}
			makeDue := func() {
				t.Helper()
				if _, err := h.store.DB().ExecContext(ctx, "UPDATE dependency_rescans SET due_at = 0, checked_at = '' WHERE job_id = ?", claim.JobID); err != nil {
					t.Fatal(err)
				}
			}
			checkWaiting()
			if got := readReport(); got.Rescan.Status != "pending" {
				t.Fatalf("new report did not queue a rescan: %+v", got.Rescan)
			}
			if tc.outcome == "failed" {
				run(0, "unavailable")
				checkWaiting()
				makeDue()
				initial := run(1, "complete")
				if initial.Rescan.CheckedAt == "" || initial.Rescan.FindingCount != 0 {
					t.Fatalf("clean rescan = %+v", initial.Rescan)
				}
				makeDue()
				checkWaiting()
				later := run(2, "complete")
				if later.Rescan.FindingCount != 1 || len(later.RescanFindings) != 1 || later.RescanFindings[0].ID != "TEST-NEW-ADVISORY" ||
					later.Rescan.CheckedAt < initial.Rescan.CheckedAt {
					t.Fatalf("upstream changes were not reflected on the same report: %+v", later)
				}
			} else {
				run(1, "complete")
			}
		}
		step()
		detail := request(http.MethodGet, api+"/pulls/1", nil, 200)
		if !strings.Contains(detail, `"status":"`+tc.outcome+`"`) {
			t.Fatalf("queue outcome = %s, want %s", detail, tc.outcome)
		}
		want := base
		if tc.outcome == "merged" {
			want = candidate.CommitSHA
		}
		if head, err := h.h.Git.BranchCommit(owner, name, "main"); err != nil || head != want {
			t.Fatalf("target = %s %v, want %s", head, err, want)
		}
	}
	wantReports := int64(len(cases) - 1)
	if removed, err := h.store.PruneDependencyReports(ctx, time.Now().Add(time.Minute)); err != nil || removed != wantReports {
		t.Fatalf("expired dependency reports removed = %d %v, want %d", removed, err, wantReports)
	}
	var remaining int
	if err := h.store.DB().QueryRowContext(ctx, "SELECT COUNT(*) FROM dependency_rescans").Scan(&remaining); err != nil || remaining != 0 {
		t.Fatalf("expired reports left inventories: %d %v", remaining, err)
	}
}

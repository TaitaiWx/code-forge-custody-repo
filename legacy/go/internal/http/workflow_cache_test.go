package http

import (
	"encoding/json"
	"fmt"
	"net/http"
	"net/http/httptest"
	"os"
	"strings"
	"testing"

	"github.com/fengwenxuan/forged/internal/store"
)

func TestWorkflowCacheIsScopedToActiveJobs(t *testing.T) {
	h := newTestHarnessWithDSN(t, os.Getenv("FORGED_TEST_CI_CAPACITY_POSTGRES_URL"))
	ctx := t.Context()
	uid := h.createUser("cache-dev", "fixture-password", false)
	createRepo := func(name string) int64 {
		t.Helper()
		id, err := h.store.CreateRepo(ctx, uid, name, "", true)
		if err != nil {
			t.Fatal(err)
		}
		return id
	}
	repo := createRepo("one")
	other := createRepo("two")
	claimedJobs := make(map[string]int64)
	claim := func(repoID int64, ref, trigger string) string {
		t.Helper()
		pipeline, err := h.store.CreatePipeline(ctx, repoID, "sha", ref, "cache.yml", trigger)
		if err != nil {
			t.Fatal(err)
		}
		jobID, err := h.store.CreateJobFull(ctx, pipeline.ID, "build", "alpine", "", "", "self-hosted")
		if err != nil {
			t.Fatal(err)
		}
		if err := h.store.QueueJobForExternalRunner(ctx, jobID); err != nil {
			t.Fatal(err)
		}
		runner, _, err := h.store.CreateRunner(ctx, store.RunnerScope{RepoID: &repoID}, "cache-worker", []string{"self-hosted"})
		if err != nil {
			t.Fatal(err)
		}
		job, err := h.store.ClaimNextJobForRunner(ctx, runner.ID)
		if err != nil || job == nil || job.JobID != jobID {
			t.Fatalf("job claim: %v (%v)", job, err)
		}
		claimedJobs[job.JobToken] = job.JobID
		return job.JobToken
	}
	main := claim(repo, "main", "push")
	mainReader := claim(repo, "main", "push")
	feature := claim(repo, "refs/heads/feature", "push")
	manual := claim(repo, "feature", "manual")
	unrelated := claim(other, "main", "push")
	review := claim(repo, "feature", "pull_request")
	const endpoint = "/api/ci/workflow-cache"
	const version = "archive-v1"
	const original = "fixture cache payload"
	send := func(method, path, token, body string, status int) string {
		t.Helper()
		request := httptest.NewRequest(method, endpoint+path, strings.NewReader(body))
		request.Header.Set("Authorization", "Bearer "+token)
		request.Header.Set("Content-Type", "application/json")
		response := httptest.NewRecorder()
		h.h.ServeHTTP(response, request)
		if response.Code != status {
			t.Fatalf("%s %s = %d (%s), want %d", method, path, response.Code, response.Body, status)
		}
		return response.Body.String()
	}
	const query = "?key=deps-v1&version=" + version
	finish := func(token, status string) {
		t.Helper()
		if err := h.store.UpdateJobStatus(ctx, claimedJobs[token], status, 0); err != nil {
			t.Fatal(err)
		}
	}
	send(http.MethodPut, query, "invalid-job-token", original, 401)
	send(http.MethodPut, query, main, original, 401)
	finish(main, "success")
	send(http.MethodPut, query, main, original, 201)
	send(http.MethodPut, query, main, "replacement", 409)
	const lookup = `{"key":"deps-v2","version":"` + version + `","restore_keys":["deps-"]}`
	var entry struct {
		ID          int64  `json:"id"`
		RestoreHit  bool   `json:"restore_hit"`
		DownloadURL string `json:"download_url"`
	}
	body := send(http.MethodPost, "/lookup", feature, lookup, 200)
	if err := json.Unmarshal([]byte(body), &entry); err != nil || !entry.RestoreHit || entry.ID <= 0 {
		t.Fatalf("default branch prefix lookup: %s (%v)", body, err)
	}
	idPath := fmt.Sprintf("/%d", entry.ID)
	if entry.DownloadURL != endpoint+idPath {
		t.Fatalf("unexpected workflow cache URL: %s", entry.DownloadURL)
	}
	owner := h.loginAs("cache-dev", "fixture-password")
	if status, _ := h.req(http.MethodGet, "/api/ci/cache/download"+idPath, owner, nil); status != 404 {
		t.Fatalf("legacy download exposed scoped cache: %d", status)
	}
	if got := send(http.MethodGet, idPath, feature, "", 200); got != original {
		t.Errorf("cache download = %q", got)
	}
	send(http.MethodGet, idPath, unrelated, "", 404)
	send(http.MethodGet, idPath, review, "", 404)
	if body := send(http.MethodPost, "/lookup", review, lookup, 200); !strings.Contains(body, `"hit":false`) {
		t.Errorf("review unexpectedly sees branch cache: %s", body)
	}
	finish(review, "success")
	send(http.MethodPut, query, review, "review run", 403)
	failed := claim(repo, "main", "push")
	finish(failed, "failure")
	send(http.MethodPut, "?key=failed&version="+version, failed, "invalid result", 401)
	finish(feature, "success")
	send(http.MethodPut, query, feature, "branch-only", 201)
	body = send(http.MethodPost, "/lookup", manual, `{"key":"deps-v1","version":"`+version+`"}`, 200)
	if err := json.Unmarshal([]byte(body), &entry); err != nil || entry.RestoreHit || entry.ID <= 0 {
		t.Fatalf("feature exact lookup: %s (%v)", body, err)
	}
	if got := send(http.MethodGet, fmt.Sprintf("/%d", entry.ID), manual, "", 200); got != "branch-only" {
		t.Errorf("manual job cache = %q", got)
	}
	send(http.MethodGet, fmt.Sprintf("/%d", entry.ID), mainReader, "", 404)
	send(http.MethodGet, fmt.Sprintf("/%d", entry.ID), feature, "", 401)
}

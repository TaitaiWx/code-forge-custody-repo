package http

import (
	"bytes"
	"crypto/sha256"
	"encoding/json"
	"fmt"
	"net/http"
	"net/http/httptest"
	"os"
	"strings"
	"testing"

	"github.com/fengwenxuan/forged/internal/store"
)

func TestGitStorageQuotaUsesOrganizationOnTagAndBranchPushes(t *testing.T) {
	h := newTestHarnessWithDSN(t, os.Getenv("FORGED_TEST_CI_CAPACITY_POSTGRES_URL"))
	h.h.InternalToken = "storage-fixture"
	const password = "forgedtest1234"
	owner := h.createUser("quota-git-owner", password, false)
	h.createUser("quota-git-operator", password, true)
	ownerSession := h.loginAs("quota-git-owner", password)
	operator := h.loginAs("quota-git-operator", password)
	ctx := t.Context()
	for _, orgName := range []string{"quota-git-full", "quota-git-open"} {
		if _, err := h.store.CreateOrg(ctx, orgName, "", owner); err != nil {
			t.Fatal(err)
		}
		if status, body := h.req(http.MethodPost, "/api/repos", ownerSession, map[string]string{"name": "project", "owner": orgName}); status != 201 {
			t.Fatalf("create repo = %d %s", status, body)
		}
	}
	if status, body := h.req(http.MethodPut, "/api/orgs/quota-git-full/storage", operator, map[string]int{"quota_bytes": 1}); status != 204 {
		t.Fatalf("set quota = %d %s", status, body)
	}
	if err := h.store.SetUserQuota(ctx, owner, 1); err != nil {
		t.Fatal(err)
	}
	check := func(org, ref, newSHA string, want int) {
		t.Helper()
		repo, err := h.store.GetRepo(ctx, org, "project")
		if err != nil {
			t.Fatal(err)
		}
		payload, err := json.Marshal(map[string]any{"repo_id": repo.ID, "old": strings.Repeat("b", 40), "new": newSHA, "ref": ref, "pusher": "quota-git-owner"})
		if err != nil {
			t.Fatal(err)
		}
		req := httptest.NewRequest(http.MethodPost, "/internal/check-push", bytes.NewReader(payload))
		req.Header.Set("Content-Type", "application/json")
		req.Header.Set("X-Forged-Internal-Token", "storage-fixture")
		response := httptest.NewRecorder()
		h.h.ServeHTTP(response, req)
		if response.Code != want {
			t.Errorf("%s %s = %d %s, want %d", org, ref, response.Code, response.Body, want)
		}
	}
	check("quota-git-full", "refs/tags/v1", strings.Repeat("a", 40), 507)
	check("quota-git-full", "refs/heads/main", strings.Repeat("a", 40), 507)
	check("quota-git-full", "refs/tags/v1", strings.Repeat("0", 40), 200)
	check("quota-git-open", "refs/heads/main", strings.Repeat("a", 40), 200)
}

func TestOrganizationStorageQuotaMetersRepositoryUploads(t *testing.T) {
	h := newTestHarnessWithDSN(t, os.Getenv("FORGED_TEST_CI_CAPACITY_POSTGRES_URL"))
	ctx := t.Context()
	const password = "forgedtest1234"
	h.createUser("storage-operator", password, true)
	leadID := h.createUser("storage-lead", password, false)
	otherID := h.createUser("storage-other", password, false)
	operator := h.loginAs("storage-operator", password)
	lead := h.loginAs("storage-lead", password)
	other := h.loginAs("storage-other", password)
	createRepo := func(orgName string, userID int64) int64 {
		t.Helper()
		org, err := h.store.CreateOrg(ctx, orgName, "", userID)
		if err != nil {
			t.Fatal(err)
		}
		id, err := h.store.CreateRepoInOrg(ctx, userID, org.ID, "project", "", true)
		if err != nil {
			t.Fatal(err)
		}
		if _, err := h.store.CreateRelease(ctx, id, userID, "v1", "v1", "", false, false); err != nil {
			t.Fatal(err)
		}
		return id
	}
	repo := createRepo("storage-alpha", leadID)
	createRepo("storage-beta", otherID)
	const settings = "/api/orgs/storage-alpha/storage"
	quota := map[string]int64{"quota_bytes": 12}
	if status, _ := h.req(http.MethodPut, settings, lead, quota); status != 403 {
		t.Errorf("org owner set quota: %d", status)
	}
	if status, body := h.req(http.MethodPut, settings, operator, quota); status != 204 {
		t.Fatalf("site admin set quota = %d %s", status, body)
	}
	if status, _ := h.req(http.MethodGet, settings, other, nil); status != 403 {
		t.Errorf("unrelated org read quota: %d", status)
	}
	pipeline, err := h.store.CreatePipeline(ctx, repo, "sha", "main", "build.yml", "push")
	if err != nil {
		t.Fatal(err)
	}
	job, err := h.store.CreateJobFull(ctx, pipeline.ID, "build", "alpine", "", "", "linux")
	if err != nil {
		t.Fatal(err)
	}
	if err := h.store.QueueJobForExternalRunner(ctx, job); err != nil {
		t.Fatal(err)
	}
	runner, _, err := h.store.CreateRunner(ctx, store.RunnerScope{RepoID: &repo}, "storage-runner", []string{"linux"})
	if err != nil {
		t.Fatal(err)
	}
	claim, err := h.store.ClaimNextJobForRunner(ctx, runner.ID)
	if err != nil || claim == nil {
		t.Fatalf("runner claim = %v %v", claim, err)
	}
	objects := make(memoryObjects)
	app := NewHandler(Deps{Store: h.store, Auth: h.auth, DataDir: t.TempDir(), ReposDir: t.TempDir(), ObjectStorage: objects})
	put := func(route, body string, sess *session, token string, want int) {
		t.Helper()
		req := httptest.NewRequest(http.MethodPut, route, strings.NewReader(body))
		if sess != nil {
			req.Header.Set("Cookie", sess.cookieJar)
			req.Header.Set("X-CSRF-Token", sess.csrf)
		}
		if token != "" {
			req.Header.Set("Authorization", "Bearer "+token)
		}
		w := httptest.NewRecorder()
		app.ServeHTTP(w, req)
		if w.Code != want {
			t.Errorf("upload %s = %d %s, want %d", route, w.Code, w.Body, want)
		}
	}
	lfsRoute := func(data string) string {
		return fmt.Sprintf("/storage-alpha/project.git/info/lfs/objects/%x", sha256.Sum256([]byte(data)))
	}
	const asset = "/api/repos/storage-alpha/project/releases/v1/assets/"
	put(lfsRoute("code"), "code", lead, "", 200)
	put("/api/ci/artifacts/output", "out", nil, claim.JobToken, 201)
	put(asset+"release", "12345", lead, "", 201)
	put(lfsRoute("code"), "code", lead, "", 200)
	put(lfsRoute("x"), "x", lead, "", 507)
	put("/api/ci/artifacts/rejected", "x", nil, claim.JobToken, 507)
	put(asset+"rejected", "x", lead, "", 507)
	if len(objects) != 3 {
		t.Errorf("quota refusals must not publish blobs, got %d stored objects", len(objects))
	}
	put("/api/repos/storage-beta/project/releases/v1/assets/independent", "ok", other, "", 201)
	var usage struct {
		Used     int64 `json:"used_bytes"`
		Quota    int64 `json:"quota_bytes"`
		LFS      int64 `json:"lfs_bytes"`
		Artifact int64 `json:"artifact_bytes"`
		Release  int64 `json:"release_bytes"`
		Pending  int64 `json:"reserved_bytes"`
	}
	if status := h.reqJSON(http.MethodGet, settings, lead, nil, &usage); status != 200 || usage.Used != 12 || usage.Quota != 12 ||
		usage.LFS != 4 || usage.Artifact != 3 || usage.Release != 5 || usage.Pending != 0 {
		t.Errorf("organization usage = HTTP %d %+v", status, usage)
	}
}

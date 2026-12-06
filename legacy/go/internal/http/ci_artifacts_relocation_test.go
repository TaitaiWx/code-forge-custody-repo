package http

import (
	"fmt"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/fengwenxuan/forged/internal/store"
)

func TestRunnerArtifactCanBeReadAfterDataDirectoryMove(t *testing.T) {
	th := newTestHarness(t)
	ctx := t.Context()
	uid := th.createUser("builder", "builderpass1234", false)
	repoID, err := th.store.CreateRepo(ctx, uid, "artifact-demo", "", false)
	if err != nil {
		t.Fatal(err)
	}
	p, err := th.store.CreatePipeline(ctx, repoID, "sha", "main", "build.yml", "push")
	if err != nil {
		t.Fatal(err)
	}
	jobID, err := th.store.CreateJobFull(ctx, p.ID, "build", "alpine", "", "", "self-hosted")
	if err != nil {
		t.Fatal(err)
	}
	if err := th.store.QueueJobForExternalRunner(ctx, jobID); err != nil {
		t.Fatal(err)
	}
	runner, _, err := th.store.CreateRunner(ctx, store.RunnerScope{RepoID: &repoID}, "builder", []string{"self-hosted"})
	if err != nil {
		t.Fatal(err)
	}
	claim, err := th.store.ClaimNextJobForRunner(ctx, runner.ID)
	if err != nil || claim == nil {
		t.Fatalf("claim: %v", err)
	}
	const payload = "verified-output"
	send := func(handler http.Handler, method, path, body, token string) *httptest.ResponseRecorder {
		request := httptest.NewRequest(method, path, strings.NewReader(body))
		if token != "" {
			request.Header.Set("Authorization", "Bearer "+token)
		}
		result := httptest.NewRecorder()
		handler.ServeHTTP(result, request)
		return result
	}
	uploaded := send(th.h, http.MethodPut, "/api/ci/artifacts/build.txt", payload, claim.JobToken)
	if uploaded.Code != http.StatusCreated {
		t.Fatalf("upload: %d %s", uploaded.Code, uploaded.Body)
	}

	a, err := th.store.GetPipelineArtifactByName(ctx, p.ID, "build.txt")
	if err != nil {
		t.Fatal(err)
	}
	if filepath.IsAbs(a.StoragePath) {
		t.Fatalf("stored an absolute path: %s", a.StoragePath)
	}
	named := send(th.h, http.MethodGet, "/api/ci/artifacts/download/by-name/build.txt", "", claim.JobToken)
	if named.Code != http.StatusOK || named.Body.String() != payload {
		t.Fatalf("download by name: %d %s", named.Code, named.Body)
	}

	original := filepath.Join(th.h.DataDir, "artifacts")
	moved := filepath.Join(t.TempDir(), "restored-artifacts")
	if err := os.Rename(original, moved); err != nil {
		t.Fatal(err)
	}
	restored := NewHandler(Deps{
		Store: th.store, Auth: th.auth, ReposDir: filepath.Join(th.h.DataDir, "repos"), ArtifactsDir: moved,
	})
	for _, storedPath := range []string{a.StoragePath, filepath.Join(original, a.StoragePath)} {
		if _, err := th.store.DB().ExecContext(ctx, "UPDATE ci_artifacts SET storage_path = ? WHERE id = ?", storedPath, a.ID); err != nil {
			t.Fatal(err)
		}
		download := send(restored, http.MethodGet, fmt.Sprintf("/api/ci/artifacts/download/%d", a.ID), "", "")
		if download.Code != http.StatusOK || download.Body.String() != payload {
			t.Fatalf("download after relocation: %d %s", download.Code, download.Body)
		}
	}
}

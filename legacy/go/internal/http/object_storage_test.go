package http

import (
	"bytes"
	"context"
	"crypto/sha256"
	"fmt"
	"io"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/fengwenxuan/forged/internal/store"
)

type memoryObjects map[string][]byte

func (m memoryObjects) Put(_ context.Context, key string, data io.ReadSeeker, size int64) error {
	contents, err := io.ReadAll(data)
	if err != nil {
		return err
	}
	if int64(len(contents)) != size {
		return io.ErrUnexpectedEOF
	}
	m[key] = contents
	return nil
}

func (m memoryObjects) Open(_ context.Context, key string) (io.ReadCloser, int64, error) {
	data, ok := m[key]
	if !ok {
		return nil, 0, os.ErrNotExist
	}
	return io.NopCloser(bytes.NewReader(data)), int64(len(data)), nil
}

func (m memoryObjects) Delete(_ context.Context, key string) error {
	delete(m, key)
	return nil
}

func TestPrivateReleaseAssetReadableOnAnotherInstance(t *testing.T) {
	th := newTestHarness(t)
	ctx := t.Context()
	uid := th.createUser("alice", "alicepass1234", false)
	repoID, err := th.store.CreateRepo(ctx, uid, "release-files", "", true)
	if err != nil {
		t.Fatal(err)
	}
	release, err := th.store.CreateRelease(ctx, repoID, uid, "v1", "v1", "", false, false)
	if err != nil {
		t.Fatal(err)
	}
	pat, _, err := th.store.CreateToken(ctx, uid, "fixture", "repo")
	if err != nil {
		t.Fatal(err)
	}
	objects := make(memoryObjects)
	instance := func(root string) *Handler {
		return NewHandler(Deps{Store: th.store, Auth: th.h.Auth, DataDir: root,
			ReposDir: filepath.Join(root, "repos"), AssetsDir: filepath.Join(root, "release-assets"), ObjectStorage: objects})
	}
	put := httptest.NewRequest(http.MethodPut, "/api/repos/alice/release-files/releases/v1/assets/hello.txt", strings.NewReader("release bytes"))
	put.Header.Set("Authorization", "Bearer "+pat)
	w := httptest.NewRecorder()
	instance(t.TempDir()).ServeHTTP(w, put)
	if w.Code != http.StatusCreated {
		t.Fatalf("upload: %d %s", w.Code, w.Body)
	}
	assets, err := th.store.ListReleaseAssets(ctx, release.ID)
	if err != nil || len(assets) != 1 || !strings.HasPrefix(assets[0].StoragePath, "s3:release-assets/") {
		t.Fatalf("release asset reference: %v %v", assets, err)
	}
	peer := instance(t.TempDir())
	get := httptest.NewRequest(http.MethodGet, "/alice/release-files/releases/download/v1/hello.txt", nil)
	w = httptest.NewRecorder()
	peer.ServeHTTP(w, get)
	if w.Code != http.StatusForbidden {
		t.Fatalf("anonymous download: %d", w.Code)
	}
	get.Header.Set("Authorization", "Bearer "+pat)
	w = httptest.NewRecorder()
	peer.ServeHTTP(w, get)
	if w.Code != http.StatusOK || w.Body.String() != "release bytes" {
		t.Fatalf("download on peer: %d %s", w.Code, w.Body)
	}
}

func TestLFSUsesSharedObjectStorageAndRepositoryAuthorization(t *testing.T) {
	th := newTestHarness(t)
	owner := th.createUser("alice", "alicepass1234", false)
	repoID, err := th.store.CreateRepo(t.Context(), owner, "large-files", "", true)
	if err != nil {
		t.Fatal(err)
	}
	objects := make(memoryObjects)
	instance := func(root string, backend memoryObjects) *Handler {
		deps := Deps{Store: th.store, Auth: th.h.Auth, DataDir: root, ReposDir: filepath.Join(root, "repos")}
		if backend != nil {
			deps.ObjectStorage = backend
		}
		return NewHandler(deps)
	}
	writer := instance(t.TempDir(), objects)
	reader := instance(t.TempDir(), objects)
	const content = "shared LFS bytes"
	oid := fmt.Sprintf("%x", sha256.Sum256([]byte(content)))
	path := "/alice/large-files.git/info/lfs/objects/" + oid
	request := func(handler http.Handler, method, body string, authenticated bool) *httptest.ResponseRecorder {
		req := httptest.NewRequest(method, path, strings.NewReader(body))
		if authenticated {
			req.SetBasicAuth("alice", "alicepass1234")
		}
		w := httptest.NewRecorder()
		handler.ServeHTTP(w, req)
		return w
	}
	if w := request(writer, http.MethodPut, content, true); w.Code != http.StatusOK {
		t.Fatalf("put: %d %s", w.Code, w.Body)
	}
	recorded, err := th.store.LookupLFSObject(t.Context(), repoID, oid)
	if err != nil || recorded == nil || !strings.HasPrefix(recorded.BlobPath, "s3:lfs/") {
		t.Fatalf("shared object metadata: %+v %v", recorded, err)
	}
	if w := request(reader, http.MethodGet, "", true); w.Code != http.StatusOK || w.Body.String() != content {
		t.Fatalf("read on another instance: %d %s", w.Code, w.Body)
	}
	if w := request(reader, http.MethodGet, "", false); w.Code != http.StatusUnauthorized || strings.Contains(w.Body.String(), content) {
		t.Fatalf("private LFS read: %d %s", w.Code, w.Body)
	}
	if w := request(instance(t.TempDir(), nil), http.MethodGet, "", true); w.Code != http.StatusServiceUnavailable {
		t.Fatalf("missing S3 configuration: %d %s", w.Code, w.Body)
	}
}

func TestRunnerCIArtifactReadableFromAnotherInstance(t *testing.T) {
	th := newTestHarness(t)
	ctx := t.Context()
	uid := th.createUser("builder", "builderpass1234", false)
	repoID, err := th.store.CreateRepo(ctx, uid, "shared-ci-artifacts", "", true)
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
	objects := make(memoryObjects)
	instance := func(root string) *Handler {
		return NewHandler(Deps{Store: th.store, Auth: th.h.Auth, DataDir: root,
			ReposDir: filepath.Join(root, "repos"), ArtifactsDir: filepath.Join(root, "artifacts"), ObjectStorage: objects})
	}
	req := httptest.NewRequest(http.MethodPut, "/api/ci/artifacts/shared.txt", strings.NewReader("shared artifact"))
	req.Header.Set("Authorization", "Bearer "+claim.JobToken)
	w := httptest.NewRecorder()
	instance(t.TempDir()).ServeHTTP(w, req)
	if w.Code != http.StatusCreated {
		t.Fatalf("put: %d %s", w.Code, w.Body)
	}
	a, err := th.store.GetPipelineArtifactByName(ctx, p.ID, "shared.txt")
	if err != nil || !strings.HasPrefix(a.StoragePath, "s3:artifacts/") {
		t.Fatalf("shared artifact: %+v %v", a, err)
	}
	req = httptest.NewRequest(http.MethodGet, "/api/ci/artifacts/download/by-name/shared.txt", nil)
	req.Header.Set("Authorization", "Bearer "+claim.JobToken)
	w = httptest.NewRecorder()
	instance(t.TempDir()).ServeHTTP(w, req)
	if w.Code != http.StatusOK || w.Body.String() != "shared artifact" {
		t.Fatalf("read on another instance: %d %s", w.Code, w.Body)
	}
}

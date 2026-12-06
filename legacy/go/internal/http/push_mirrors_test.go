package http

import (
	"context"
	"encoding/json"
	"net/http"
	"net/http/cgi"
	"net/http/httptest"
	"os"
	"os/exec"
	"path/filepath"
	"strconv"
	"strings"
	"testing"
	"time"

	gitsvc "github.com/fengwenxuan/forged/internal/git"
	"github.com/fengwenxuan/forged/internal/mirror"
	"github.com/fengwenxuan/forged/internal/store"
	"github.com/fengwenxuan/forged/internal/store/storetest"
)

func TestPushMirrorRejectsDestinationsUntilAnOperatorAllowsThem(t *testing.T) {
	h := newTestHarness(t)
	h.createUser("mirror-owner", "test-password", false)
	owner := h.loginAs("mirror-owner", "test-password")
	status, body := h.req(http.MethodPost, "/api/repos", owner, map[string]string{"name": "source"})
	if status != http.StatusCreated {
		t.Fatalf("create source repository = %d %s", status, body)
	}
	status, body = h.req(http.MethodPost, "/api/repos/mirror-owner/source/push-mirrors", owner,
		map[string]string{"url": "https://backup.example.test/source.git"})
	if status != http.StatusForbidden {
		t.Fatalf("configure with no allowed origin = %d %s, want 403", status, body)
	}
}

func TestPushMirrorOverSmartHTTP(t *testing.T) {
	testPushMirrorOverSmartHTTP(t, "")
}

func TestPushMirrorOverSmartHTTPPostgres(t *testing.T) {
	dsn := os.Getenv("FORGED_TEST_CI_CAPACITY_POSTGRES_URL")
	if dsn == "" {
		t.Skip("FORGED_TEST_CI_CAPACITY_POSTGRES_URL is required for PostgreSQL integration")
	}
	testPushMirrorOverSmartHTTP(t, storetest.PostgresSchema(t, dsn))
}

func testPushMirrorOverSmartHTTP(t *testing.T, dsn string) {
	t.Helper()
	ctx := context.Background()
	const base = "/api/repos/mirror-owner/source/push-mirrors"
	const token = "fixture-destination-token"
	gitPath, err := exec.LookPath("git")
	if err != nil {
		t.Fatal(err)
	}
	git := func(dir string, args ...string) string {
		t.Helper()
		cmd := exec.CommandContext(ctx, gitPath, append([]string{"-C", dir}, args...)...)
		data, err := cmd.CombinedOutput()
		if err != nil {
			t.Fatalf("git %v: %v: %s", args, err, data)
		}
		return strings.TrimSpace(string(data))
	}
	dstRoot := t.TempDir()
	dst := filepath.Join(dstRoot, "destination.git")
	git(dstRoot, "init", "--bare", dst)
	git(dst, "config", "http.receivepack", "true")
	if dsn == "" {
		git(dst, "config", "receive.advertiseAtomic", "false")
	}
	backend := &cgi.Handler{Path: gitPath, Args: []string{"http-backend"}, Env: []string{
		"GIT_PROJECT_ROOT=" + dstRoot, "GIT_HTTP_EXPORT_ALL=1", "REMOTE_USER=mirror-user",
	}}
	destination := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		user, pass, ok := r.BasicAuth()
		if !ok || user != "mirror-user" || pass != token {
			w.Header().Set("WWW-Authenticate", `Basic realm="fixture"`)
			http.Error(w, "authentication required", http.StatusUnauthorized)
			return
		}
		backend.ServeHTTP(w, r)
	}))
	t.Cleanup(destination.Close)
	policy, err := mirror.NewPolicy([]string{destination.URL})
	if err != nil {
		t.Fatal(err)
	}
	h := newTestHarnessWithDSN(t, dsn, func(deps *Deps) {
		deps.PushMirrorPolicy = policy
		deps.SecretKey = []byte("0123456789abcdef0123456789abcdef")
	})
	ownerID := h.createUser("mirror-owner", "test-password", false)
	otherID := h.createUser("mirror-other", "test-password", false)
	owner := h.loginAs("mirror-owner", "test-password")
	other := h.loginAs("mirror-other", "test-password")
	status, body := h.req(http.MethodPost, "/api/repos", owner, map[string]string{"name": "source"})
	if status != http.StatusCreated {
		t.Fatalf("create source repository = %d %s", status, body)
	}
	source, err := h.store.GetRepo(ctx, "mirror-owner", "source")
	if err != nil || source.OwnerID != ownerID {
		t.Fatalf("load source repository: %v", err)
	}
	sha, err := h.h.Git.InitFirstCommit("mirror-owner", "source", "main", "README.md", "first", "Mirror Owner", "owner@example.test", "first")
	if err != nil {
		t.Fatal(err)
	}
	sourceDir := h.h.Git.Path("mirror-owner", "source")
	git(sourceDir, "update-ref", "refs/tags/v1", sha)
	git(sourceDir, "update-ref", "refs/heads/delete-me", sha)
	git(sourceDir, "update-ref", "refs/heads/rename-me", sha)
	git(sourceDir, "update-ref", "refs/forged/private", sha)
	get := func(method, path string, actor *session, request any, want int) []byte {
		t.Helper()
		status, body := h.req(method, path, actor, request)
		if status != want || strings.Contains(string(body), token) {
			t.Fatalf("%s %s = %d %s, want %d and no credential", method, path, status, strings.ReplaceAll(string(body), token, "[redacted]"), want)
		}
		return body
	}
	config := map[string]string{"url": destination.URL + "/destination.git", "username": "mirror-user", "token": token}
	get(http.MethodGet, base, other, nil, http.StatusForbidden)
	get(http.MethodPost, base, owner, map[string]string{"url": destination.URL + "/destination.git?secret=1"}, http.StatusBadRequest)
	var created store.PushMirror
	if err := json.Unmarshal(get(http.MethodPost, base, owner, config, http.StatusCreated), &created); err != nil {
		t.Fatal(err)
	}
	if !created.HasCredential || created.ID == 0 || created.Status != "pending" {
		t.Fatalf("unexpected create response %+v", created)
	}
	path := base + "/" + strconv.FormatInt(created.ID, 10)
	get(http.MethodPost, base, owner, config, http.StatusConflict)
	get(http.MethodGet, base, owner, nil, http.StatusOK)
	read := func() *store.PushMirror {
		t.Helper()
		current, err := h.store.GetPushMirror(ctx, source.ID, created.ID)
		if err != nil {
			t.Fatal(err)
		}
		return current
	}
	process := func(want string) {
		t.Helper()
		worked, err := h.h.PushMirrors.ProcessOne(ctx)
		current := read()
		if !worked || err != nil || current.Status != want {
			t.Fatalf("worker returned %t %v, status %s (%s), want %s", worked, err, current.Status, current.LastError, want)
		}
	}
	if sealed := read().Credential; sealed == token || sealed == "" {
		t.Fatal("mirror credential was not encrypted")
	}
	process("success")
	if got := git(dst, "for-each-ref", "--format=%(refname)"); got != "refs/heads/delete-me\nrefs/heads/main\nrefs/heads/rename-me\nrefs/tags/v1" {
		t.Fatalf("wrong destination refs: %s", got)
	}
	git(dst, "update-ref", "refs/heads/standalone", sha)
	tree := git(dst, "rev-parse", sha+"^{tree}")
	remoteCommit := git(dst, "-c", "user.name=Remote", "-c", "user.email=remote@example.test", "commit-tree", tree, "-p", sha, "-m", "remote-only")
	git(dst, "update-ref", "refs/heads/main", remoteCommit)
	next, err := h.h.Git.FileEdit("mirror-owner", "source", "main", "README.md", "second", "Mirror Owner", "owner@example.test", "second")
	if err != nil {
		t.Fatal(err)
	}
	git(sourceDir, "update-ref", "refs/tags/v2", next)
	git(sourceDir, "update-ref", "-d", "refs/heads/delete-me")
	before := read()
	event := gitsvc.ReceivedPush{ID: "mirror-test-event", RepoID: source.ID, Pusher: "mirror-owner", At: time.Now(),
		Updates: []gitsvc.RefUpdate{{Name: "refs/heads/main", Before: sha, After: next}},
	}
	for range 2 {
		if err := h.h.DispatchReceivedPush(ctx, event); err != nil {
			t.Fatal(err)
		}
	}
	if after := read(); after.Status != "pending" || after.Generation != before.Generation+1 || after.DueAtMS >= before.DueAtMS {
		t.Fatalf("journal did not schedule exactly one early mirror attempt (generation %d to %d, status %s)", before.Generation, after.Generation, after.Status)
	}
	get(http.MethodPost, path+"/sync", owner, nil, http.StatusAccepted)
	process("diverged")
	if got := git(dst, "rev-parse", "refs/heads/main", "refs/heads/delete-me", "refs/tags/v2"); got != remoteCommit+"\n"+sha+"\n"+next {
		t.Fatalf("default synchronization changed a diverged or deleted ref, or skipped a healthy ref: %s", got)
	}
	git(sourceDir, "update-ref", "-d", "refs/heads/rename-me")
	git(sourceDir, "update-ref", "refs/heads/rename-me/child", next)
	get(http.MethodPatch, path, owner, map[string]bool{"overwrite_diverged": true, "prune_deleted": true}, http.StatusOK)
	process("success")
	if got := git(dst, "for-each-ref", "--format=%(refname)"); got != "refs/heads/main\nrefs/heads/rename-me/child\nrefs/heads/standalone\nrefs/tags/v1\nrefs/tags/v2" {
		t.Fatalf("wrong destination refs after pruning: %s", got)
	}
	if got := git(dst, "rev-parse", "refs/heads/main"); got != next {
		t.Fatalf("mirror did not replace the independent branch after opt-in: %s", got)
	}
	git(dst, "update-ref", "refs/heads/rename-me/child", remoteCommit)
	git(sourceDir, "update-ref", "-d", "refs/heads/rename-me/child")
	get(http.MethodPost, path+"/sync", owner, nil, http.StatusAccepted)
	process("diverged")
	if got := git(dst, "rev-parse", "refs/heads/rename-me/child"); got != remoteCommit {
		t.Fatalf("pruning removed an independently updated remote branch: %s", got)
	}
	if err := h.store.TransferRepo(ctx, source.ID, otherID, nil); err != nil {
		t.Fatal(err)
	}
	current := read()
	if current.Enabled || current.HasCredential || current.OverwriteDiverged || current.PruneDeleted || len(current.SyncedRefs) != 0 || current.Status != "paused" {
		t.Fatal("repository transfer retained an active mirror, credential, or ref history")
	}
	if worked, err := h.h.PushMirrors.ProcessOne(ctx); worked || err != nil {
		t.Fatalf("paused mirror processed = %t %v", worked, err)
	}
}

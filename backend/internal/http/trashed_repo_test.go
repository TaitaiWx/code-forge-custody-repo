package http

import (
	"bytes"
	"context"
	"net/http"
	"path/filepath"
	"testing"
	"time"
)

// rawReq issues a request with optional basic auth, returning the status.
// Used for the git smart-HTTP / LFS surface which authenticates via Basic.
func (h *testHarness) rawReq(method, path, user, pass, contentType string, body []byte) int {
	h.t.Helper()
	req, err := http.NewRequest(method, h.srv.URL+path, bytes.NewReader(body))
	if err != nil {
		h.t.Fatalf("build req: %v", err)
	}
	if contentType != "" {
		req.Header.Set("Content-Type", contentType)
	}
	if user != "" {
		req.SetBasicAuth(user, pass)
	}
	client := &http.Client{Timeout: 10 * time.Second}
	resp, err := client.Do(req)
	if err != nil {
		h.t.Fatalf("do req %s %s: %v", method, path, err)
	}
	defer resp.Body.Close()
	return resp.StatusCode
}

// TestTrashedRepo_HiddenFromGitHTTPAndDownloads guards against soft-deleted
// repos staying clonable / pushable / downloadable over HTTP while they sit
// in the trash (SSH already rejects them).
func TestTrashedRepo_HiddenFromGitHTTPAndDownloads(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "trashme", "is_private": false,
	}, nil)
	seedRealRepo(t, filepath.Join(th.h.dataDir, "repos"), "alice", "trashme")

	repo, err := th.store.GetRepo(context.Background(), "alice", "trashme")
	if err != nil {
		t.Fatalf("get repo: %v", err)
	}

	lfsBody := []byte(`{"operation":"download","objects":[{"oid":"` +
		"0000000000000000000000000000000000000000000000000000000000000000" + `","size":1}]}`)
	const owner, pass = "alice", "alicepass1234"

	type probe struct {
		name        string
		method      string
		path        string
		user        string
		contentType string
		body        []byte
	}
	probes := []probe{
		{name: "info/refs upload-pack anon", method: "GET", path: "/alice/trashme.git/info/refs?service=git-upload-pack"},
		{name: "info/refs upload-pack owner", method: "GET", path: "/alice/trashme.git/info/refs?service=git-upload-pack", user: owner},
		{name: "info/refs receive-pack owner", method: "GET", path: "/alice/trashme.git/info/refs?service=git-receive-pack", user: owner},
		{name: "upload-pack owner", method: "POST", path: "/alice/trashme.git/git-upload-pack", user: owner, contentType: "application/x-git-upload-pack-request", body: []byte("0000")},
		{name: "receive-pack owner", method: "POST", path: "/alice/trashme.git/git-receive-pack", user: owner, contentType: "application/x-git-receive-pack-request", body: []byte("0000")},
		{name: "lfs batch owner", method: "POST", path: "/alice/trashme.git/info/lfs/objects/batch", user: owner, contentType: "application/vnd.git-lfs+json", body: lfsBody},
		{name: "lfs download owner", method: "GET", path: "/alice/trashme.git/info/lfs/objects/0000000000000000000000000000000000000000000000000000000000000000", user: owner},
		{name: "archive github-style", method: "GET", path: "/alice/trashme/archive/main.tar.gz"},
		{name: "archive codeload-style", method: "GET", path: "/alice/trashme/tar.gz/main"},
		{name: "release asset download", method: "GET", path: "/alice/trashme/releases/download/v1/x.bin"},
		{name: "rest branches", method: "GET", path: "/api/repos/alice/trashme/branches"},
		{name: "rest blob", method: "GET", path: "/api/repos/alice/trashme/blob/main/README.md"},
	}

	// Sanity: while live, clone advertisement + archive work.
	if st := th.rawReq("GET", "/alice/trashme.git/info/refs?service=git-upload-pack", "", "", "", nil); st != http.StatusOK {
		t.Fatalf("live repo info/refs = %d, want 200", st)
	}
	if st := th.rawReq("GET", "/alice/trashme/archive/main.tar.gz", "", "", "", nil); st != http.StatusOK {
		t.Fatalf("live repo archive = %d, want 200", st)
	}

	if err := th.store.SoftDeleteRepo(context.Background(), repo.ID); err != nil {
		t.Fatalf("soft delete: %v", err)
	}

	for _, p := range probes {
		pw := ""
		if p.user != "" {
			pw = pass
		}
		if st := th.rawReq(p.method, p.path, p.user, pw, p.contentType, p.body); st != http.StatusNotFound {
			t.Errorf("%s: trashed repo status = %d, want 404", p.name, st)
		}
	}

	// Restoring from trash brings the git surface back.
	if err := th.store.RestoreRepo(context.Background(), repo.ID); err != nil {
		t.Fatalf("restore: %v", err)
	}
	if st := th.rawReq("GET", "/alice/trashme.git/info/refs?service=git-upload-pack", "", "", "", nil); st != http.StatusOK {
		t.Errorf("restored repo info/refs = %d, want 200", st)
	}
}

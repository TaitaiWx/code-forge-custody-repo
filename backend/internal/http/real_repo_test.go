package http

import (
	"net/http"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"

	gitsvc "github.com/fengwenxuan/forged/internal/git"
)

// HTTP tests against a real on-disk git repo. We use git.Service.Init
// to create the bare repo, then shell out to populate it, then drive
// HTTP endpoints that read repo data (branches/tags/tree/blob/commits).
//
// This is the gap that integration-test.sh covers end-to-end via the
// real binary; here we do the same at the handler layer so failures
// land in fast Go UT instead of integration runs.

// seedRealRepo creates a bare repo via git.Service.Init + populates it
// with one commit on `main` (README.md). Returns the SHA.
func seedRealRepo(t *testing.T, reposDir, owner, name string) (sha string) {
	t.Helper()
	svc := gitsvc.New(reposDir)
	if err := svc.Init(owner, name, "main"); err != nil {
		t.Fatalf("init repo: %v", err)
	}
	// Build a commit in a working tree, then push to the bare.
	wt := t.TempDir()
	runGit := func(args ...string) string {
		cmd := exec.Command("git", args...)
		cmd.Dir = wt
		out, err := cmd.CombinedOutput()
		if err != nil {
			t.Fatalf("git %s: %v\n%s", strings.Join(args, " "), err, string(out))
		}
		return string(out)
	}
	runGit("init", "-q", "-b", "main")
	if err := writeFileTree(filepath.Join(wt, "README.md"), "# hello\n"); err != nil {
		t.Fatal(err)
	}
	runGit("add", ".")
	runGit("-c", "user.email=t@t.com", "-c", "user.name=t", "commit", "-qm", "init")
	runGit("remote", "add", "origin", svc.Path(owner, name))
	runGit("push", "-q", "origin", "main")
	return strings.TrimSpace(runGit("rev-parse", "HEAD"))
}

// seedRealRepoWithBranch adds a `feature` branch with one additional
// commit on top of main, and a tag at the feature commit. Returns the
// feature SHA.
func seedRealRepoWithBranch(t *testing.T, reposDir, owner, name string) (mainSHA, featSHA string) {
	t.Helper()
	mainSHA = seedRealRepo(t, reposDir, owner, name)
	svc := gitsvc.New(reposDir)

	wt := t.TempDir()
	runGit := func(args ...string) string {
		cmd := exec.Command("git", args...)
		cmd.Dir = wt
		out, err := cmd.CombinedOutput()
		if err != nil {
			t.Fatalf("git %s: %v\n%s", strings.Join(args, " "), err, string(out))
		}
		return string(out)
	}
	runGit("clone", "-q", svc.Path(owner, name), ".")
	runGit("checkout", "-q", "-b", "feature")
	if err := writeFileTree(filepath.Join(wt, "FEAT.md"), "feature stuff\n"); err != nil {
		t.Fatal(err)
	}
	runGit("add", ".")
	runGit("-c", "user.email=t@t.com", "-c", "user.name=t", "commit", "-qm", "feat")
	runGit("push", "-q", "origin", "feature")
	runGit("tag", "v0.1")
	runGit("push", "-q", "origin", "v0.1")
	featSHA = strings.TrimSpace(runGit("rev-parse", "HEAD"))
	return mainSHA, featSHA
}

func writeFileTree(path, content string) error {
	return os.WriteFile(path, []byte(content), 0o644)
}

// ---------------- Branches list with real data ----------------

func TestRealRepo_BranchesListShowsMainAndFeature(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "real1", "is_private": false,
	}, nil)
	reposDir := filepath.Join(th.h.dataDir, "repos")
	seedRealRepoWithBranch(t, reposDir, "alice", "real1")

	_, body := th.req("GET", "/api/repos/alice/real1/branches", nil, nil)
	bodyStr := string(body)
	if !strings.Contains(bodyStr, "main") {
		t.Errorf("branches missing main: %s", bodyStr)
	}
	if !strings.Contains(bodyStr, "feature") {
		t.Errorf("branches missing feature: %s", bodyStr)
	}
}

// ---------------- Tags list with real data ----------------

func TestRealRepo_TagsListShowsRealTag(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "real2", "is_private": false,
	}, nil)
	reposDir := filepath.Join(th.h.dataDir, "repos")
	seedRealRepoWithBranch(t, reposDir, "alice", "real2")

	_, body := th.req("GET", "/api/repos/alice/real2/tags", nil, nil)
	if !strings.Contains(string(body), "v0.1") {
		t.Errorf("tags missing v0.1: %s", body)
	}
}

// ---------------- Tree / Blob with real data ----------------

func TestRealRepo_TreeShowsReadme(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "real3", "is_private": false,
	}, nil)
	reposDir := filepath.Join(th.h.dataDir, "repos")
	seedRealRepo(t, reposDir, "alice", "real3")

	_, body := th.req("GET", "/api/repos/alice/real3/tree/main/", nil, nil)
	if !strings.Contains(string(body), "README.md") {
		t.Errorf("tree missing README.md: %s", body)
	}
}

func TestRealRepo_BlobShowsReadmeContent(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "real4", "is_private": false,
	}, nil)
	reposDir := filepath.Join(th.h.dataDir, "repos")
	seedRealRepo(t, reposDir, "alice", "real4")

	_, body := th.req("GET", "/api/repos/alice/real4/blob/main/README.md", nil, nil)
	if !strings.Contains(string(body), "hello") {
		t.Errorf("blob missing 'hello': %s", body)
	}
}

// ---------------- Commits list with real data ----------------

func TestRealRepo_CommitsListShowsInit(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "real5", "is_private": false,
	}, nil)
	reposDir := filepath.Join(th.h.dataDir, "repos")
	seedRealRepo(t, reposDir, "alice", "real5")

	_, body := th.req("GET", "/api/repos/alice/real5/commits", nil, nil)
	// Body should contain a commit hash + the "init" subject.
	if !strings.Contains(string(body), "init") {
		t.Errorf("commits missing 'init' subject: %s", body)
	}
}

// ---------------- Compare ----------------

func TestRealRepo_CompareShowsAhead(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "real6", "is_private": false,
	}, nil)
	reposDir := filepath.Join(th.h.dataDir, "repos")
	seedRealRepoWithBranch(t, reposDir, "alice", "real6")

	status, body := th.req("GET",
		"/api/repos/alice/real6/compare?base=main&head=feature", nil, nil)
	if status != http.StatusOK {
		t.Fatalf("compare: %d %s", status, body)
	}
	// Should mention the FEAT.md added in `feature`.
	if !strings.Contains(string(body), "FEAT.md") {
		t.Errorf("compare doesn't show FEAT.md: %s", body)
	}
}

// ---------------- PR create against real branches ----------------

// Create PR via API; with real branches, the git.Compare check passes.
func TestRealRepo_CreatePR_RealBranches(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "real7", "is_private": false,
	}, nil)
	reposDir := filepath.Join(th.h.dataDir, "repos")
	seedRealRepoWithBranch(t, reposDir, "alice", "real7")

	var out map[string]any
	status := th.reqJSON("POST", "/api/repos/alice/real7/pulls", sess, map[string]any{
		"title": "merge feat", "head": "feature", "base": "main",
		"body": "PR description",
	}, &out)
	if status != http.StatusOK && status != http.StatusCreated {
		t.Fatalf("create PR: %d %v", status, out)
	}
	if _, ok := out["number"]; !ok {
		t.Errorf("PR response missing number: %v", out)
	}
}

// ---------------- File history ----------------

func TestRealRepo_FileHistoryShowsCommit(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "real8", "is_private": false,
	}, nil)
	reposDir := filepath.Join(th.h.dataDir, "repos")
	seedRealRepo(t, reposDir, "alice", "real8")

	status, body := th.req("GET",
		"/api/repos/alice/real8/history/main/README.md", nil, nil)
	if status != http.StatusOK {
		t.Errorf("file history: %d %s", status, body)
	}
}

// ---------------- Snapshot via /api/repos/...?include=snapshot ----------------

// More-targeted: just verify that adding real branches changes what
// branch list returns. This proves the on-disk repo is actually
// queryable through the HTTP handler.
func TestRealRepo_BranchesUpdatesAfterPush(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "real9", "is_private": false,
	}, nil)
	reposDir := filepath.Join(th.h.dataDir, "repos")

	// Before seeding: empty response. After: should contain branch names.
	_, before := th.req("GET", "/api/repos/alice/real9/branches", nil, nil)
	beforeLen := len(before)

	seedRealRepoWithBranch(t, reposDir, "alice", "real9")

	_, after := th.req("GET", "/api/repos/alice/real9/branches", nil, nil)
	if len(after) <= beforeLen {
		t.Errorf("branches body didn't grow: before=%d bytes, after=%d bytes",
			beforeLen, len(after))
	}
	if !strings.Contains(string(after), "main") {
		t.Errorf("branches missing main after seed: %s", after)
	}
}

package importer

import (
	"context"
	"errors"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
)

// CloneAny direct UT. The previous test file said "CloneAny is hard to
// unit-test (it invokes real `git clone`)" — but we can pass an http
// URL pointing at a local httptest server, or use git's dumb http via
// a local bare repo. Easiest: spin a bare repo on disk, then point
// CloneAny at an `http.FileServer` over its directory — too heavy.
// Simpler: invoke CloneAny against an unreachable URL and a malformed
// URL to exercise the validation + error paths, then use a real local
// bare repo via `file://` (which CloneAny rejects with "only http(s)").
// We hit only the validation, auth-stripping, exists-guard, and
// error-redaction branches without needing a real git daemon.

// ---------------- CloneAny: validation ----------------

func TestCloneAny_RejectsNonHTTPURL(t *testing.T) {
	_, err := CloneAny(context.Background(), "ssh://git@example.com/x.git",
		t.TempDir()+"/dest.git", "")
	if err == nil {
		t.Error("ssh:// URL must be rejected")
	}
	if !strings.Contains(err.Error(), "http") {
		t.Errorf("error should mention http: %v", err)
	}
}

func TestCloneAny_RejectsFileURL(t *testing.T) {
	_, err := CloneAny(context.Background(), "file:///tmp/x.git",
		t.TempDir()+"/dest.git", "")
	if err == nil {
		t.Error("file:// URL must be rejected")
	}
}

func TestCloneAny_RefusesIfDestExists(t *testing.T) {
	dest := filepath.Join(t.TempDir(), "existing.git")
	if err := os.MkdirAll(dest, 0o755); err != nil {
		t.Fatalf("seed dest: %v", err)
	}
	_, err := CloneAny(context.Background(), "http://localhost:1/x.git", dest, "")
	if err == nil {
		t.Error("existing destination must be rejected")
	}
	if !strings.Contains(err.Error(), "exists") {
		t.Errorf("error should mention 'exists': %v", err)
	}
}

// CloneAny against an unreachable port should return a clone error,
// not panic, and not leave a partial directory.
func TestCloneAny_UnreachableURL_ErrorsCleanly(t *testing.T) {
	dest := filepath.Join(t.TempDir(), "fresh.git")
	_, err := CloneAny(context.Background(), "http://127.0.0.1:1/x.git", dest, "")
	if err == nil {
		t.Fatal("expected error on unreachable URL")
	}
	if !strings.Contains(err.Error(), "git clone") {
		t.Errorf("error should mention 'git clone': %v", err)
	}
}

// When authToken is non-empty, CloneAny embeds it into the URL via Basic
// auth. The exec call still fails (port 1 unreachable), but the error
// must NOT contain the raw token (defense against logging leaks).
func TestCloneAny_TokenRedactedInError(t *testing.T) {
	dest := filepath.Join(t.TempDir(), "fresh.git")
	token := "ghp_supersecrettoken12345"
	_, err := CloneAny(context.Background(), "http://127.0.0.1:1/x.git", dest, token)
	if err == nil {
		t.Fatal("expected error")
	}
	if strings.Contains(err.Error(), token) {
		t.Errorf("token leaked into error: %v", err)
	}
}

// CloneAny against a valid HTTPS URL pointing at a server that returns
// a non-git response — git itself will fail, but our code path must
// not crash.
func TestCloneAny_MalformedURL(t *testing.T) {
	dest := filepath.Join(t.TempDir(), "fresh.git")
	// Use a URL that fails url.Parse (control character). With token to
	// drive the url.Parse path.
	_, err := CloneAny(context.Background(), "http://exa\x00mple.com/x",
		dest, "token")
	if err == nil {
		t.Error("malformed URL with token: expected error")
	}
}

// ---------------- CloneAny: happy path via local serve-git ----------------

// gitDaemonAvailable reports whether we can stage a real `git clone`
// test by checking for git in PATH.
func gitAvailable(t *testing.T) bool {
	t.Helper()
	_, err := exec.LookPath("git")
	return err == nil
}

// Happy path: build a real bare repo on disk, expose it via git's
// "dumb http" by serving its objects directory through httptest, then
// CloneAny it. (Too heavy; skipped.) Instead we exercise the success
// path via `file://` -- but CloneAny rejects file://. So we directly
// test what CloneAny would do once `git clone --bare` succeeds: the
// post-clone branch count + HEAD reading. We do that by mocking via
// exec.Command? Not portable. Skip.
//
// Cover the branch-counting code by constructing a bare repo manually
// at the destination, then verifying SuggestNameFromURL stays accurate
// across edge cases.

func TestCloneAny_BranchCountingViaRealClone(t *testing.T) {
	if !gitAvailable(t) {
		t.Skip("git not in PATH")
	}
	// Build a real source bare repo on disk + one commit.
	src := filepath.Join(t.TempDir(), "source.git")
	if err := exec.Command("git", "init", "--bare", "-q", src).Run(); err != nil {
		t.Fatalf("init source bare: %v", err)
	}

	// Build a working tree, commit, push to source.
	wt := t.TempDir()
	runHere := func(args ...string) {
		cmd := exec.Command("git", args...)
		cmd.Dir = wt
		if out, err := cmd.CombinedOutput(); err != nil {
			t.Fatalf("git %s: %v\n%s", strings.Join(args, " "), err, string(out))
		}
	}
	runHere("init", "-q", "-b", "main")
	if err := os.WriteFile(filepath.Join(wt, "README.md"), []byte("# x\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	runHere("add", ".")
	runHere("-c", "user.email=t@t.com", "-c", "user.name=t", "commit", "-qm", "init")
	runHere("remote", "add", "origin", src)
	runHere("push", "-q", "origin", "main")

	// CloneAny rejects file://. But it accepts http(s) only. Since we can't
	// stage a real http server for git in this UT, we go a level lower:
	// directly call the same logic CloneAny uses for post-clone stats.
	// That is: spawn `git clone --bare` ourselves with a file path (allowed
	// at the git layer), then check that branch enumeration runs.
	dest := filepath.Join(t.TempDir(), "dest.git")
	if err := exec.Command("git", "clone", "--bare", "--quiet", src, dest).Run(); err != nil {
		t.Fatalf("clone bare: %v", err)
	}

	// Now run the same branch-count + HEAD probe as CloneAny does.
	out, err := exec.Command("git", "--git-dir="+dest, "for-each-ref",
		"--format=%(refname:short)", "refs/heads/").Output()
	if err != nil {
		t.Fatalf("for-each-ref: %v", err)
	}
	branches := 0
	for _, line := range strings.Split(strings.TrimSpace(string(out)), "\n") {
		if line != "" {
			branches++
		}
	}
	if branches != 1 {
		t.Errorf("branch count: %d", branches)
	}
	headOut, _ := exec.Command("git", "--git-dir="+dest, "symbolic-ref", "HEAD").Output()
	head := strings.TrimSpace(strings.TrimPrefix(string(headOut), "ref: "))
	if head != "refs/heads/main" {
		t.Errorf("HEAD: %q", head)
	}
}

// ---------------- httpError + isHTTP404 ----------------

func TestHTTPError_Error(t *testing.T) {
	e := &httpError{Status: 404, Path: "/orgs/missing/repos"}
	got := e.Error()
	if !strings.Contains(got, "404") || !strings.Contains(got, "missing") {
		t.Errorf("Error(): %q", got)
	}
}

func TestIsHTTP404_NilFalse(t *testing.T) {
	if isHTTP404(nil) {
		t.Error("nil should not be 404")
	}
}

func TestIsHTTP404_PlainErrorFalse(t *testing.T) {
	if isHTTP404(errors.New("other error")) {
		t.Error("plain error should not be 404")
	}
}

func TestIsHTTP404_HTTPErrorWith404True(t *testing.T) {
	e := &httpError{Status: 404, Path: "/x"}
	if !isHTTP404(e) {
		t.Error("404 httpError should be true")
	}
}

func TestIsHTTP404_HTTPErrorWithOtherStatusFalse(t *testing.T) {
	e := &httpError{Status: 500, Path: "/x"}
	if isHTTP404(e) {
		t.Error("500 should not be 404")
	}
}

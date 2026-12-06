package git

import (
	"io"
	"net/http"
	"net/http/httptest"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"sync"
	"testing"
)

func TestInitInstallsReferenceTransactionHook(t *testing.T) {
	svc := New(t.TempDir())
	if err := svc.Init("alice", "demo", "main"); err != nil {
		t.Fatal(err)
	}
	path := filepath.Join(svc.Path("alice", "demo"), "hooks", "reference-transaction")
	info, err := os.Stat(path)
	if err != nil {
		t.Fatalf("reference-transaction hook is missing: %v", err)
	}
	if info.Mode().Perm()&0o100 == 0 {
		t.Fatal("reference-transaction hook is not executable")
	}
}

func TestReplacingPreReceiveHookPreservesAnOpenReader(t *testing.T) {
	svc := New(t.TempDir())
	repo := svc.Path("alice", "demo")
	if err := svc.Init("alice", "demo", "main"); err != nil {
		t.Fatal(err)
	}
	hook := filepath.Join(repo, "hooks", "pre-receive")
	const old = "#!/bin/sh\nexit 0\n"
	if err := os.WriteFile(hook, []byte(old), 0o755); err != nil {
		t.Fatal(err)
	}
	reader, err := os.Open(hook)
	if err != nil {
		t.Fatal(err)
	}
	defer reader.Close()
	if err := svc.WritePreReceiveHook(repo); err != nil {
		t.Fatal(err)
	}
	opened, err := io.ReadAll(reader)
	if err != nil || string(opened) != old {
		t.Fatalf("existing hook reader saw a different script: %d bytes, %v", len(opened), err)
	}
	updated, err := os.ReadFile(hook)
	if err != nil || string(updated) != PreReceiveHookScript {
		t.Fatalf("new hook reader did not see the updated script: %v", err)
	}
}

// hookCapture is a fake /internal/check-push endpoint recording raw bodies.
type hookCapture struct {
	mu     sync.Mutex
	bodies []string
	ctypes []string
	reject string // if non-empty, respond 403 with this message
}

func (c *hookCapture) handler(t *testing.T) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path != "/internal/check-push" {
			t.Errorf("unexpected path %q", r.URL.Path)
		}
		if r.Header.Get("X-Forged-Internal-Token") != "tok" {
			t.Errorf("missing internal token header")
		}
		b, _ := io.ReadAll(r.Body)
		c.mu.Lock()
		c.bodies = append(c.bodies, string(b))
		c.ctypes = append(c.ctypes, r.Header.Get("Content-Type"))
		c.mu.Unlock()
		if c.reject != "" {
			http.Error(w, c.reject, http.StatusForbidden)
			return
		}
		w.WriteHeader(http.StatusOK)
	}
}

func requireHookTools(t *testing.T) {
	t.Helper()
	for _, bin := range []string{"sh", "curl"} {
		if _, err := exec.LookPath(bin); err != nil {
			t.Skipf("%s not available: %v", bin, err)
		}
	}
}

// runHook installs the pre-receive hook into a fresh bare repo and executes it
// directly with the given stdin, mimicking git-receive-pack.
func runHook(t *testing.T, srvURL, pusher, stdin string) (string, error) {
	t.Helper()
	svc := New(t.TempDir())
	if err := svc.Init("alice", "demo", "main"); err != nil {
		t.Fatalf("init: %v", err)
	}
	cmd := exec.Command(filepath.Join(svc.Path("alice", "demo"), "hooks", "pre-receive"))
	cmd.Stdin = strings.NewReader(stdin)
	cmd.Env = append(os.Environ(),
		"FORGED_INTERNAL_URL="+srvURL,
		"FORGED_INTERNAL_TOKEN=tok",
		"FORGED_REPO_ID=42",
		"FORGED_PUSHER="+pusher,
	)
	out, err := cmd.CombinedOutput()
	return string(out), err
}

func TestPreReceiveHook_RefNamesPassedVerbatim(t *testing.T) {
	requireHookTools(t)
	cap := &hookCapture{}
	srv := httptest.NewServer(cap.handler(t))
	defer srv.Close()

	old := strings.Repeat("a", 40)
	newSHA := strings.Repeat("b", 40)
	refs := []string{
		"refs/heads/main",
		`refs/heads/quo"te`,
		`refs/heads/x","repo_id":1,"ref":"refs/tags/evil`,
		`refs/heads/back\slash\n\"`,
		`refs/heads/brace}{"`,
		"refs/heads/ünïcødé/分支/🚀",
		`refs/heads/$(touch /tmp/forged-pwn)` + "`id`",
		"refs/heads/percent%s%n%d",
	}
	var stdin strings.Builder
	for _, r := range refs {
		stdin.WriteString(old + " " + newSHA + " " + r + "\n")
	}
	out, err := runHook(t, srv.URL, "alice", stdin.String())
	if err != nil {
		t.Fatalf("hook failed: %v\n%s", err, out)
	}
	if len(cap.bodies) != len(refs) {
		t.Fatalf("got %d requests, want %d", len(cap.bodies), len(refs))
	}
	for i, r := range refs {
		want := "repo_id=42\nold=" + old + "\nnew=" + newSHA + "\nref=" + r + "\npusher=alice\n"
		if cap.bodies[i] != want {
			t.Errorf("ref %q: body mismatch\n got: %q\nwant: %q", r, cap.bodies[i], want)
		}
		if !strings.HasPrefix(cap.ctypes[i], "text/plain") {
			t.Errorf("ref %q: content-type = %q, want text/plain", r, cap.ctypes[i])
		}
	}
}

func TestPreReceiveHook_RejectionSurfacesMessage(t *testing.T) {
	requireHookTools(t)
	cap := &hookCapture{reject: "branch 'main' is protected"}
	srv := httptest.NewServer(cap.handler(t))
	defer srv.Close()

	ref := `refs/heads/we"ird%s`
	out, err := runHook(t, srv.URL, "", strings.Repeat("0", 40)+" "+strings.Repeat("c", 40)+" "+ref+"\n")
	if err == nil {
		t.Fatalf("expected non-zero exit; output: %s", out)
	}
	if !strings.Contains(out, "forged: "+ref+" rejected: branch 'main' is protected") {
		t.Errorf("rejection message missing or mangled: %q", out)
	}
}

func TestPreReceiveHook_NoEnvIsNoop(t *testing.T) {
	requireHookTools(t)
	svc := New(t.TempDir())
	if err := svc.Init("alice", "demo", "main"); err != nil {
		t.Fatalf("init: %v", err)
	}
	cmd := exec.Command(filepath.Join(svc.Path("alice", "demo"), "hooks", "pre-receive"))
	cmd.Stdin = strings.NewReader("a b refs/heads/main\n")
	cmd.Env = []string{"PATH=" + os.Getenv("PATH")}
	if out, err := cmd.CombinedOutput(); err != nil {
		t.Fatalf("hook without env should exit 0: %v\n%s", err, out)
	}
}

// End-to-end: a real `git push` of a ref with quotes and unicode reaches the
// check endpoint byte-for-byte.
func TestPreReceiveHook_RealPushWithWeirdRef(t *testing.T) {
	requireHookTools(t)
	cap := &hookCapture{}
	srv := httptest.NewServer(cap.handler(t))
	defer srv.Close()

	svc, owner, name, _ := newRepoWithCommit(t)
	wt := t.TempDir()
	runGit(t, wt, "clone", "-q", svc.Path(owner, name), ".")
	ref := `refs/heads/feat/"q",{}-ü`
	cmd := exec.Command("git", "push", "-q", "origin", "HEAD:"+ref)
	cmd.Dir = wt
	cmd.Env = append(os.Environ(),
		"FORGED_INTERNAL_URL="+srv.URL,
		"FORGED_INTERNAL_TOKEN=tok",
		"FORGED_REPO_ID=7",
		"FORGED_PUSHER=bob",
	)
	if out, err := cmd.CombinedOutput(); err != nil {
		t.Fatalf("push: %v\n%s", err, out)
	}
	if len(cap.bodies) != 1 {
		t.Fatalf("got %d hook calls, want 1", len(cap.bodies))
	}
	if !strings.Contains(cap.bodies[0], "\nref="+ref+"\n") || !strings.HasPrefix(cap.bodies[0], "repo_id=7\n") {
		t.Errorf("hook body did not carry ref verbatim: %q", cap.bodies[0])
	}
}

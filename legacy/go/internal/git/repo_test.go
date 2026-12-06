package git

import (
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
)

func fileExists(p string) bool {
	_, err := os.Stat(p)
	return err == nil
}

// runGit runs a git command in the given dir and returns combined output, failing the test on error.
func runGit(t *testing.T, dir string, args ...string) string {
	t.Helper()
	cmd := exec.Command("git", args...)
	cmd.Dir = dir
	out, err := cmd.CombinedOutput()
	if err != nil {
		t.Fatalf("git %s: %v\n%s", strings.Join(args, " "), err, string(out))
	}
	return string(out)
}

func newRepoWithCommit(t *testing.T) (svc *Service, owner, name string, commitSHA string) {
	t.Helper()
	root := t.TempDir()
	svc = New(root)
	owner, name = "alice", "demo"
	if err := svc.Init(owner, name, "main"); err != nil {
		t.Fatalf("init: %v", err)
	}
	// Build content in a temp working dir then push to the bare repo.
	wt := t.TempDir()
	runGit(t, wt, "init", "-q", "-b", "main")
	if err := writeFile(filepath.Join(wt, "README.md"), "# hello"); err != nil {
		t.Fatal(err)
	}
	runGit(t, wt, "add", ".")
	runGit(t, wt, "-c", "user.email=t@t.com", "-c", "user.name=t", "commit", "-qm", "init")
	runGit(t, wt, "remote", "add", "origin", svc.Path(owner, name))
	runGit(t, wt, "push", "-q", "origin", "main")
	out := runGit(t, wt, "rev-parse", "HEAD")
	commitSHA = strings.TrimSpace(out)
	return
}

func TestInitAndBranches(t *testing.T) {
	svc, owner, name, sha := newRepoWithCommit(t)
	bs, err := svc.Branches(owner, name)
	if err != nil {
		t.Fatalf("branches: %v", err)
	}
	if len(bs) != 1 || bs[0].Name != "main" || bs[0].Commit != sha {
		t.Errorf("expected single 'main' branch at %s, got %+v", sha[:7], bs)
	}
}

func TestCommitsAndTreeAndBlob(t *testing.T) {
	svc, owner, name, _ := newRepoWithCommit(t)

	cs, err := svc.Commits(owner, name, "main", 10)
	if err != nil {
		t.Fatalf("commits: %v", err)
	}
	if len(cs) != 1 || cs[0].Subject != "init" {
		t.Errorf("commits: %+v", cs)
	}

	tree, err := svc.Tree(owner, name, "main", "")
	if err != nil {
		t.Fatalf("tree: %v", err)
	}
	if len(tree) != 1 || tree[0].Name != "README.md" || tree[0].Type != "blob" {
		t.Errorf("tree: %+v", tree)
	}

	blob, err := svc.Blob(owner, name, "main", "README.md")
	if err != nil {
		t.Fatalf("blob: %v", err)
	}
	if string(blob) != "# hello" {
		t.Errorf("blob content: %q", string(blob))
	}
}

func TestSnapshot(t *testing.T) {
	svc, owner, name, sha := newRepoWithCommit(t)
	snap, err := svc.Snapshot(owner, name)
	if err != nil {
		t.Fatalf("snap: %v", err)
	}
	if snap["refs/heads/main"] != sha {
		t.Errorf("snapshot mismatch: %+v", snap)
	}
}

func TestMergeFastForward(t *testing.T) {
	svc, owner, name, _ := newRepoWithCommit(t)

	// Create feature branch with extra commit. clone wants an empty dest dir.
	parent := t.TempDir()
	wt := filepath.Join(parent, "wt")
	runGit(t, parent, "clone", "-q", svc.Path(owner, name), "wt")
	runGit(t, wt, "checkout", "-q", "-b", "feature")
	if err := writeFile(filepath.Join(wt, "FEATURE.md"), "feat"); err != nil {
		t.Fatal(err)
	}
	runGit(t, wt, "add", ".")
	runGit(t, wt, "-c", "user.email=t@t.com", "-c", "user.name=t", "commit", "-qm", "feature")
	runGit(t, wt, "push", "-q", "origin", "feature")

	sha, err := svc.MergeFastForward(owner, name, "feature", "main")
	if err != nil {
		t.Fatalf("ff merge: %v", err)
	}
	bs, _ := svc.Branches(owner, name)
	var got string
	for _, b := range bs {
		if b.Name == "main" {
			got = b.Commit
		}
	}
	if got != sha {
		t.Errorf("main not advanced: want %s got %s", sha[:7], got[:7])
	}
}

func TestCloneBareToFork(t *testing.T) {
	svc, owner, name, _ := newRepoWithCommit(t)
	if _, err := svc.CloneBareTo(owner, name, "bob", "demo-fork"); err != nil {
		t.Fatalf("clone: %v", err)
	}
	if !svc.Exists("bob", "demo-fork") {
		t.Error("forked repo should exist")
	}
	bs, _ := svc.Branches("bob", "demo-fork")
	if len(bs) != 1 || bs[0].Name != "main" {
		t.Errorf("fork should have main branch, got %+v", bs)
	}
	// Pre-receive hook should be installed.
	hookPath := filepath.Join(svc.Path("bob", "demo-fork"), "hooks", "pre-receive")
	if !fileExists(hookPath) {
		t.Errorf("pre-receive hook not installed at %s", hookPath)
	}
}

func TestWikiInitAndWrite(t *testing.T) {
	root := t.TempDir()
	svc := New(root)
	if err := svc.WikiInit("alice", "demo"); err != nil {
		t.Fatalf("wiki init: %v", err)
	}
	pages, err := svc.ListWikiPages("alice", "demo")
	if err != nil {
		t.Fatalf("list (empty): %v", err)
	}
	if len(pages) != 0 {
		t.Errorf("empty wiki should have 0 pages, got %d", len(pages))
	}

	sha1, err := svc.WriteWikiPage("alice", "demo", "Home", "# Home", "alice", "a@x.com", "init")
	if err != nil {
		t.Fatalf("write Home: %v", err)
	}
	if sha1 == "" {
		t.Error("expected a sha")
	}
	if _, err := svc.WriteWikiPage("alice", "demo", "Contributing", "# Contrib", "alice", "a@x.com", "add"); err != nil {
		t.Fatalf("write Contrib: %v", err)
	}
	pages, _ = svc.ListWikiPages("alice", "demo")
	if len(pages) != 2 {
		t.Errorf("expected 2 pages, got %d (%+v)", len(pages), pages)
	}
	got, err := svc.ReadWikiPage("alice", "demo", "Home")
	if err != nil || got != "# Home" {
		t.Errorf("read Home: err=%v content=%q", err, got)
	}
	if _, err := svc.WriteWikiPage("alice", "demo", "Home", "# Home", "alice", "a@x.com", "record revision"); err != nil {
		t.Fatalf("rewrite Home: %v", err)
	}
	for _, page := range []string{"Contributing", "Home"} {
		if err := svc.DeleteWikiPage("alice", "demo", page, "alice", "a@x.com"); err != nil {
			t.Fatalf("delete %s: %v", page, err)
		}
	}
	pages, err = svc.ListWikiPages("alice", "demo")
	if err != nil || len(pages) != 0 {
		t.Fatalf("wiki pages after deletion: %v, %v", pages, err)
	}
}

func TestLanguageStats(t *testing.T) {
	svc, owner, name, _ := newRepoWithCommit(t)
	stats, total, err := svc.LanguageStats(owner, name, "main")
	if err != nil {
		t.Fatalf("stats: %v", err)
	}
	if total == 0 {
		t.Error("expected non-zero total")
	}
	if stats["Markdown"] == 0 {
		t.Errorf("expected Markdown bytes, got %+v", stats)
	}
}

func TestImageDetection(t *testing.T) {
	pngHeader := []byte{0x89, 'P', 'N', 'G', '\r', '\n', 0x1a, '\n'}
	if DetectImageContentType(pngHeader) != "image/png" {
		t.Error("PNG header not detected")
	}
	if DetectImageContentType([]byte("hello world")) != "" {
		t.Error("text should not be detected as image")
	}
}

func TestIsLikelyBinary(t *testing.T) {
	if IsLikelyBinary([]byte("hello world\n")) {
		t.Error("text should not be binary")
	}
	if !IsLikelyBinary(append([]byte{0x89, 0x50, 0x4e, 0x47}, make([]byte, 100)...)) {
		t.Error("bytes with NULs should be binary")
	}
}

// --- helpers ---

func writeFile(path, content string) error {
	return os.WriteFile(path, []byte(content), 0o644)
}

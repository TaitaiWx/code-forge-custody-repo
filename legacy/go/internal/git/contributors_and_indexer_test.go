package git

import (
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
)

// Round 27 batch 2: cover the contributor aggregation, full-text
// indexable file collection, FetchFromRepo cross-repo fetch, wiki
// delete, and the GPG/signature pure helpers.

// ---------------- AggregateContributors ----------------

func TestAggregateContributors_SingleAuthor(t *testing.T) {
	svc, owner, name, _ := newRepoWithCommit(t)
	got, err := svc.AggregateContributors(owner, name, "main", 100)
	if err != nil {
		t.Fatalf("aggregate: %v", err)
	}
	if len(got) != 1 {
		t.Fatalf("expected 1 contributor, got %d: %+v", len(got), got)
	}
	if got[0].Email != "t@t.com" {
		t.Errorf("email: %q", got[0].Email)
	}
	if got[0].Commits != 1 {
		t.Errorf("commits: %d", got[0].Commits)
	}
}

func TestAggregateContributors_MultipleAuthors(t *testing.T) {
	svc, owner, name, _ := newRepoWithCommit(t)
	// Add commits from two more authors.
	wt := t.TempDir()
	cloneCmd := exec.Command("git", "clone", svc.Path(owner, name), wt)
	if out, err := cloneCmd.CombinedOutput(); err != nil {
		t.Fatalf("clone: %v\n%s", err, out)
	}
	runHere := func(args ...string) {
		c := exec.Command("git", args...)
		c.Dir = wt
		if out, err := c.CombinedOutput(); err != nil {
			t.Fatalf("git %s: %v\n%s", strings.Join(args, " "), err, out)
		}
	}
	for i, email := range []string{"alice@x.com", "bob@x.com"} {
		writeFile(filepath.Join(wt, "doc.md"), strings.Repeat("x", i+1))
		runHere("add", ".")
		runHere("-c", "user.email="+email, "-c", "user.name="+strings.Split(email, "@")[0],
			"commit", "-qm", "from "+email)
	}
	runHere("push", "-q", "origin", "main")

	got, err := svc.AggregateContributors(owner, name, "main", 100)
	if err != nil {
		t.Fatalf("aggregate: %v", err)
	}
	emails := map[string]int{}
	for _, c := range got {
		emails[strings.ToLower(c.Email)] = c.Commits
	}
	if emails["alice@x.com"] != 1 || emails["bob@x.com"] != 1 || emails["t@t.com"] != 1 {
		t.Errorf("emails+commits: %+v", emails)
	}
}

func TestAggregateContributors_MaxCommitsBounded(t *testing.T) {
	svc, owner, name, _ := newRepoWithCommit(t)
	// With maxCommits=0 it falls back to 50000 (the default). With
	// maxCommits=1, only the first commit is counted.
	got, err := svc.AggregateContributors(owner, name, "main", 1)
	if err != nil {
		t.Fatalf("aggregate: %v", err)
	}
	total := 0
	for _, c := range got {
		total += c.Commits
	}
	if total != 1 {
		t.Errorf("maxCommits=1: total=%d", total)
	}
}

func TestAggregateContributors_UnknownRepoErrors(t *testing.T) {
	svc := New(t.TempDir())
	_, err := svc.AggregateContributors("nobody", "nothing", "main", 100)
	if err == nil {
		t.Error("expected error on unknown repo")
	}
}

func TestAggregateContributors_UnknownRefErrors(t *testing.T) {
	svc, owner, name, _ := newRepoWithCommit(t)
	_, err := svc.AggregateContributors(owner, name, "no-such-branch", 100)
	if err == nil {
		t.Error("expected error on unknown ref")
	}
}

// ---------------- CollectIndexable ----------------

func TestCollectIndexable_FindsReadme(t *testing.T) {
	svc, owner, name, _ := newRepoWithCommit(t)
	files, err := svc.CollectIndexable(owner, name, "main")
	if err != nil {
		t.Fatalf("collect: %v", err)
	}
	var sawReadme bool
	for _, f := range files {
		if f.Path == "README.md" {
			sawReadme = true
			if !strings.Contains(f.Content, "hello") {
				t.Errorf("README content: %q", f.Content)
			}
		}
	}
	if !sawReadme {
		t.Error("README.md missing from index")
	}
}

func TestCollectIndexable_SkipsLargeAndBinary(t *testing.T) {
	svc, owner, name, _ := newRepoWithCommit(t)
	// Add a tiny file (kept) and a "large" file (skipped if >256KB).
	if _, err := svc.FileEdit(owner, name, "main",
		"small.txt", "hi\n", "Alice", "a@x.test", "add small"); err != nil {
		t.Fatalf("add small: %v", err)
	}
	if _, err := svc.FileEdit(owner, name, "main",
		"big.txt", strings.Repeat("a", 300*1024), "Alice", "a@x.test", "add big"); err != nil {
		t.Fatalf("add big: %v", err)
	}
	files, _ := svc.CollectIndexable(owner, name, "main")
	var sawSmall, sawBig bool
	for _, f := range files {
		if f.Path == "small.txt" {
			sawSmall = true
		}
		if f.Path == "big.txt" {
			sawBig = true
		}
	}
	if !sawSmall {
		t.Error("small.txt missing")
	}
	if sawBig {
		t.Error("big.txt (>256KB) should be skipped")
	}
}

func TestCollectIndexable_SkipsVendoredDirs(t *testing.T) {
	svc, owner, name, _ := newRepoWithCommit(t)
	// Add a vendored file (skipped per shouldSkipPath).
	if _, err := svc.FileEdit(owner, name, "main",
		"node_modules/foo/index.js", "module.exports = {};", "Alice", "a@x.test", "vendor"); err != nil {
		t.Fatalf("vendor: %v", err)
	}
	files, _ := svc.CollectIndexable(owner, name, "main")
	for _, f := range files {
		if strings.HasPrefix(f.Path, "node_modules/") {
			t.Errorf("vendored file leaked into index: %s", f.Path)
		}
	}
}

func TestCollectIndexable_UnknownRepoErrors(t *testing.T) {
	svc := New(t.TempDir())
	_, err := svc.CollectIndexable("nobody", "nothing", "main")
	if err == nil {
		t.Error("expected error on unknown repo")
	}
}

// ---------------- FetchFromRepo ----------------

func TestFetchFromRepo_CrossRepoFetch(t *testing.T) {
	svc := New(t.TempDir())

	// Source repo with a commit on 'feature' branch.
	if err := svc.Init("alice", "src", "main"); err != nil {
		t.Fatalf("init src: %v", err)
	}
	if _, err := svc.InitFirstCommit("alice", "src", "main",
		"R.md", "x", "Alice", "a@x.test", "init"); err != nil {
		t.Fatalf("first commit: %v", err)
	}
	if _, err := svc.FileEdit("alice", "src", "main",
		"feat.md", "feature\n", "Alice", "a@x.test", "feat"); err != nil {
		t.Fatalf("feat edit: %v", err)
	}

	// Target repo (will fetch source's main as a synthetic ref).
	if err := svc.Init("alice", "dst", "main"); err != nil {
		t.Fatalf("init dst: %v", err)
	}
	if _, err := svc.InitFirstCommit("alice", "dst", "main",
		"R.md", "x", "Alice", "a@x.test", "init"); err != nil {
		t.Fatalf("dst first commit: %v", err)
	}

	destRef := NewForkSnapshotRef(42, "main")
	if err := svc.FetchFromRepo(t.Context(), "alice", "dst", "alice", "src", "main", destRef); err != nil {
		t.Fatalf("FetchFromRepo: %v", err)
	}
}

func TestFetchFromRepo_UnknownSourceErrors(t *testing.T) {
	svc := New(t.TempDir())
	if err := svc.Init("alice", "dst", "main"); err != nil {
		t.Fatalf("init dst: %v", err)
	}
	err := svc.FetchFromRepo(t.Context(), "alice", "dst", "nobody", "ghost", "main", "refs/forks/x/y")
	if err == nil {
		t.Error("expected error fetching from non-existent source")
	}
}

// ---------------- FingerprintFromArmoredKey (pure helper) ----------------

func TestFingerprintFromArmoredKey_GarbageInputErrors(t *testing.T) {
	_, _, _, err := FingerprintFromArmoredKey("not a key")
	if err == nil {
		t.Error("expected error for non-armored input")
	}
}

func TestFingerprintFromArmoredKey_EmptyInputErrors(t *testing.T) {
	_, _, _, err := FingerprintFromArmoredKey("")
	if err == nil {
		t.Error("expected error for empty input")
	}
}

// VerifyArmoredSignature against garbage — must error, not panic.
func TestVerifyArmoredSignature_GarbageInputErrors(t *testing.T) {
	_, err := VerifyArmoredSignature("payload", "not a signature", "not a key")
	if err == nil {
		t.Error("expected error for garbage signature")
	}
}

// ReadCommitSignature on an unknown repo: error (not panic).
func TestReadCommitSignature_UnknownRepoErrors(t *testing.T) {
	svc := New(t.TempDir())
	_, err := svc.ReadCommitSignature("nobody", "nothing", "abc")
	if err == nil {
		t.Error("expected error on unknown repo")
	}
}

// ReadCommitSignature on an unsigned commit: Signed=false, no error.
func TestReadCommitSignature_UnsignedCommitReturnsUnsigned(t *testing.T) {
	svc, owner, name, sha := newRepoWithCommit(t)
	info, err := svc.ReadCommitSignature(owner, name, sha)
	if err != nil {
		t.Fatalf("ReadCommitSignature: %v", err)
	}
	if info.Signed {
		t.Error("unsigned commit reported as Signed=true")
	}
}

// ---------------- DeleteWikiPage ----------------

func TestDeleteWikiPage_InvalidPageNameErrors(t *testing.T) {
	svc := New(t.TempDir())
	err := svc.DeleteWikiPage("alice", "w", "../escape", "n", "n@n")
	if err == nil {
		t.Error("expected error for invalid page name")
	}
}

func TestDeleteWikiPage_UnknownRepoErrors(t *testing.T) {
	svc := New(t.TempDir())
	err := svc.DeleteWikiPage("nobody", "nothing", "Home", "n", "n@n")
	if err == nil {
		t.Error("expected error on unknown wiki repo")
	}
}

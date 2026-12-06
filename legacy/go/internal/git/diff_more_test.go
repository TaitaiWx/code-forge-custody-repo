package git

import (
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func mkdirAll(p string) error { return os.MkdirAll(p, 0o755) }

// More real-repo git tests: CommitDiff, Merge (squash/regular), Blame,
// MergeFastForward edge cases.

// ---------------- CommitDiff ----------------

func TestCommitDiff_SurfacesAddedFile(t *testing.T) {
	svc, owner, name, _, _, featSHA := newRepoWithFeatureBranch(t)
	cd, err := svc.CommitDiff(owner, name, featSHA)
	if err != nil {
		t.Fatalf("CommitDiff: %v", err)
	}
	if cd.Commit.Subject == "" {
		t.Error("commit subject empty")
	}
	foundFeat := false
	for _, f := range cd.Files {
		if f.To == "FEAT.md" || f.From == "FEAT.md" {
			foundFeat = true
			break
		}
	}
	if !foundFeat {
		t.Errorf("FEAT.md not surfaced in CommitDiff: %+v", cd.Files)
	}
}

func TestCommitDiff_FirstCommitInRepo(t *testing.T) {
	// The root commit has no parent. CommitDiff against the empty tree
	// should still produce a list of "added" files — what an "Initial
	// commit" PR looks like.
	svc, owner, name, sha := newRepoWithCommit(t)
	cd, err := svc.CommitDiff(owner, name, sha)
	if err != nil {
		t.Fatalf("CommitDiff(root): %v", err)
	}
	if len(cd.Files) == 0 {
		t.Error("root commit diff should list added files, got empty")
	}
}

func TestCommitDiff_UnknownRefErrors(t *testing.T) {
	svc, owner, name, _ := newRepoWithCommit(t)
	_, err := svc.CommitDiff(owner, name, "deadbeef0000000000000000000000000000beef")
	if err == nil {
		t.Error("CommitDiff with garbage SHA returned no error")
	}
}

// ---------------- Merge (real merge commit) ----------------

func TestMerge_SquashStyle(t *testing.T) {
	svc, owner, name, _, _, _ := newRepoWithFeatureBranch(t)
	sha, err := svc.Merge(owner, name, "feature", "main",
		MergeSquash, "Merge feature", "test", "t@t.com")
	if err != nil {
		t.Fatalf("Merge squash: %v", err)
	}
	if sha == "" {
		t.Error("Merge squash returned empty SHA")
	}
	// After squash-merge, main should contain FEAT.md.
	blob, err := svc.Blob(owner, name, "main", "FEAT.md")
	if err != nil {
		t.Errorf("FEAT.md missing after squash merge: %v", err)
	}
	if !strings.Contains(string(blob), "feature") {
		t.Errorf("FEAT.md content: %q", blob)
	}
}

func TestMergeFastForward_DivergedHistoryErrors(t *testing.T) {
	svc, owner, name, wt, _, _ := newRepoWithFeatureBranch(t)
	// Make main move forward independently so the branches diverge.
	pushCommit(t, wt, "main", "MAIN.md", "main update", "advance main")
	_, err := svc.MergeFastForward(owner, name, "feature", "main")
	if err == nil {
		t.Error("FF merge of diverged branches should error")
	}
}

// ---------------- Blame ----------------

func TestBlame_SurfacesAuthorAndLineCount(t *testing.T) {
	svc, owner, name, _ := newRepoWithCommit(t)
	lines, err := svc.Blame(owner, name, "main", "README.md")
	if err != nil {
		t.Fatalf("Blame: %v", err)
	}
	if len(lines) == 0 {
		t.Error("Blame returned no lines for README.md")
	}
	// Every blame line should have a non-empty SHA + author.
	for i, l := range lines {
		if l.Hash == "" {
			t.Errorf("line %d: empty Hash", i)
		}
		if l.Author == "" {
			t.Errorf("line %d: empty Author", i)
		}
	}
}

func TestBlame_NonexistentFileErrors(t *testing.T) {
	svc, owner, name, _ := newRepoWithCommit(t)
	_, err := svc.Blame(owner, name, "main", "no-such-file")
	if err == nil {
		t.Error("Blame on nonexistent file: no error")
	}
}

// ---------------- Snapshot ----------------

func TestSnapshot_IncludesAllBranches(t *testing.T) {
	svc, owner, name, _, mainSHA, featSHA := newRepoWithFeatureBranch(t)
	snap, err := svc.Snapshot(owner, name)
	if err != nil {
		t.Fatalf("Snapshot: %v", err)
	}
	if snap["refs/heads/main"] != mainSHA {
		t.Errorf("snapshot main: %q vs expected %q", snap["refs/heads/main"], mainSHA)
	}
	if snap["refs/heads/feature"] != featSHA {
		t.Errorf("snapshot feature: %q vs expected %q", snap["refs/heads/feature"], featSHA)
	}
}

// ---------------- Tree subpath ----------------

func TestTree_SubpathReturnsFilesInDir(t *testing.T) {
	svc, owner, name, _, _, _ := newRepoWithFeatureBranch(t)
	// Add a nested file via a separate push.
	parent := t.TempDir()
	wt := filepath.Join(parent, "wt")
	runGit(t, parent, "clone", "-q", svc.Path(owner, name), "wt")
	runGit(t, wt, "checkout", "-q", "main")
	// writeFile doesn't mkdir parent; create the subdir explicitly.
	srcDir := filepath.Join(wt, "src")
	if err := mkdirAll(srcDir); err != nil {
		t.Fatal(err)
	}
	if err := writeFile(filepath.Join(srcDir, "main.go"), "package main"); err != nil {
		t.Fatal(err)
	}
	runGit(t, wt, "add", ".")
	runGit(t, wt, "-c", "user.email=t@t.com", "-c", "user.name=t",
		"commit", "-qm", "add src")
	runGit(t, wt, "push", "-q", "origin", "main")

	tree, err := svc.Tree(owner, name, "main", "src")
	if err != nil {
		t.Fatalf("Tree(src): %v", err)
	}
	found := false
	for _, e := range tree {
		if e.Name == "main.go" {
			found = true
		}
	}
	if !found {
		t.Errorf("Tree(src) missing main.go: %+v", tree)
	}
}

// ---------------- Branches list isolation ----------------

func TestBranches_MultipleBranchesAfterFeaturePush(t *testing.T) {
	svc, owner, name, _, _, _ := newRepoWithFeatureBranch(t)
	bs, err := svc.Branches(owner, name)
	if err != nil {
		t.Fatalf("Branches: %v", err)
	}
	if len(bs) != 2 {
		t.Errorf("want 2 branches, got %d: %+v", len(bs), bs)
	}
	names := map[string]bool{}
	for _, b := range bs {
		names[b.Name] = true
	}
	if !names["main"] || !names["feature"] {
		t.Errorf("missing branches: %v", names)
	}
}

// ---------------- LanguageStats with mixed-language repo ----------------

func TestLanguageStats_MixedRepo(t *testing.T) {
	svc, owner, name, _ := newRepoWithCommit(t)
	parent := t.TempDir()
	wt := filepath.Join(parent, "wt")
	runGit(t, parent, "clone", "-q", svc.Path(owner, name), "wt")
	runGit(t, wt, "checkout", "-q", "main")
	if err := writeFile(filepath.Join(wt, "x.go"), "package main\nfunc main() {}\n"); err != nil {
		t.Fatal(err)
	}
	if err := writeFile(filepath.Join(wt, "y.py"), "print('hi')\n"); err != nil {
		t.Fatal(err)
	}
	runGit(t, wt, "add", ".")
	runGit(t, wt, "-c", "user.email=t@t.com", "-c", "user.name=t",
		"commit", "-qm", "add code")
	runGit(t, wt, "push", "-q", "origin", "main")

	stats, total, err := svc.LanguageStats(owner, name, "main")
	if err != nil {
		t.Fatalf("LanguageStats: %v", err)
	}
	if total == 0 {
		t.Error("total bytes is 0")
	}
	if stats["Go"] == 0 {
		t.Errorf("Go bytes: 0 (stats: %+v)", stats)
	}
	if stats["Python"] == 0 {
		t.Errorf("Python bytes: 0 (stats: %+v)", stats)
	}
}

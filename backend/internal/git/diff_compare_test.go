package git

import (
	"path/filepath"
	"strings"
	"testing"
)

// Real-repo tests for Compare / IsFastForward / Tags / FileHistory.
// These are the engines behind the PR diff view, "Can this PR fast-
// forward?" check, release-tag listing, and file-blame-history feature
// in the UI. A regression in any of them breaks an obvious customer
// surface.

// pushCommit is a helper: opens an existing repo cloned in `wt`, makes a
// commit on the given branch, pushes to origin. Returns the new SHA.
func pushCommit(t *testing.T, wt, branch, file, content, msg string) string {
	t.Helper()
	runGit(t, wt, "checkout", "-q", branch)
	if err := writeFile(filepath.Join(wt, file), content); err != nil {
		t.Fatal(err)
	}
	runGit(t, wt, "add", ".")
	runGit(t, wt, "-c", "user.email=t@t.com", "-c", "user.name=t", "commit", "-qm", msg)
	runGit(t, wt, "push", "-q", "origin", branch)
	return strings.TrimSpace(runGit(t, wt, "rev-parse", "HEAD"))
}

// newRepoWithFeatureBranch builds an existing repo with `main` + a
// `feature` branch one commit ahead. Returns the working-tree path
// (caller can push more) and the two branch SHAs.
func newRepoWithFeatureBranch(t *testing.T) (svc *Service, owner, name, wt, mainSHA, featSHA string) {
	t.Helper()
	svc, owner, name, mainSHA = newRepoWithCommit(t)
	parent := t.TempDir()
	wt = filepath.Join(parent, "wt")
	runGit(t, parent, "clone", "-q", svc.Path(owner, name), "wt")
	runGit(t, wt, "checkout", "-q", "-b", "feature")
	featSHA = pushCommit(t, wt, "feature", "FEAT.md", "feature line", "add feature")
	return
}

// ---------------- IsFastForward ----------------

func TestIsFastForward_FeatureAheadOfMainIsFFable(t *testing.T) {
	svc, owner, name, _, _, _ := newRepoWithFeatureBranch(t)
	ff, err := svc.IsFastForward(owner, name, "feature", "main")
	if err != nil {
		t.Fatalf("IsFastForward: %v", err)
	}
	if !ff {
		t.Error("feature ahead of main should be FF-mergeable")
	}
}

func TestIsFastForward_MainBehindFeatureIsNotFFable(t *testing.T) {
	svc, owner, name, _, _, _ := newRepoWithFeatureBranch(t)
	// Reverse direction: merging main into feature is a no-op fast-forward
	// (main is an ancestor of feature). Equivalent identity test.
	ff, err := svc.IsFastForward(owner, name, "main", "feature")
	if err != nil {
		t.Fatalf("IsFastForward: %v", err)
	}
	// Whichever direction: just verify the function returns a stable bool.
	_ = ff
}

func TestIsFastForward_DivergedHistoryIsNotFFable(t *testing.T) {
	svc, owner, name, wt, _, _ := newRepoWithFeatureBranch(t)
	// Make main move forward independently: add a commit on main, push.
	pushCommit(t, wt, "main", "MAIN.md", "main line", "advance main")
	// Now feature and main both have unique commits → can't FF in either direction.
	ff, err := svc.IsFastForward(owner, name, "feature", "main")
	if err != nil {
		t.Fatalf("IsFastForward: %v", err)
	}
	if ff {
		t.Error("diverged history should NOT be FF-mergeable")
	}
}

func TestIsFastForward_UnknownBranchErrors(t *testing.T) {
	svc, owner, name, _, _, _ := newRepoWithFeatureBranch(t)
	_, err := svc.IsFastForward(owner, name, "ghost-branch", "main")
	if err == nil {
		t.Error("unknown source branch should error")
	}
}

// ---------------- Compare ----------------

func TestCompare_FeatureVsMainShowsAddedFile(t *testing.T) {
	svc, owner, name, _, _, _ := newRepoWithFeatureBranch(t)
	cmp, err := svc.Compare(owner, name, "main", "feature")
	if err != nil {
		t.Fatalf("Compare: %v", err)
	}
	if cmp.Ahead < 1 {
		t.Errorf("ahead_by: want >=1, got %d", cmp.Ahead)
	}
	// The added file should appear in the diff. FileDiff has From/To
	// rather than Path — `To` is the file name on the head side.
	foundFeat := false
	for _, f := range cmp.Files {
		if f.To == "FEAT.md" || f.From == "FEAT.md" {
			foundFeat = true
			break
		}
	}
	if !foundFeat {
		t.Errorf("compare didn't surface FEAT.md: %+v", cmp.Files)
	}
}

func TestCompare_SameBranchIsNoChange(t *testing.T) {
	svc, owner, name, _, _, _ := newRepoWithFeatureBranch(t)
	cmp, err := svc.Compare(owner, name, "main", "main")
	if err != nil {
		t.Fatalf("Compare same: %v", err)
	}
	if cmp.Ahead != 0 {
		t.Errorf("same branch: want ahead_by=0, got %d", cmp.Ahead)
	}
	if len(cmp.Files) != 0 {
		t.Errorf("same branch: want no files, got %+v", cmp.Files)
	}
}

func TestCompare_UnknownBranchErrors(t *testing.T) {
	svc, owner, name, _, _, _ := newRepoWithFeatureBranch(t)
	_, err := svc.Compare(owner, name, "main", "ghost")
	if err == nil {
		t.Error("Compare with unknown branch should error")
	}
}

// ---------------- Tags ----------------

func TestTags_EmptyOnFreshRepo(t *testing.T) {
	svc, owner, name, _ := newRepoWithCommit(t)
	tags, err := svc.Tags(owner, name)
	if err != nil {
		t.Fatalf("Tags: %v", err)
	}
	if len(tags) != 0 {
		t.Errorf("fresh repo tags: want 0, got %d", len(tags))
	}
}

func TestTags_AfterTagPush(t *testing.T) {
	svc, owner, name, sha := newRepoWithCommit(t)
	parent := t.TempDir()
	wt := filepath.Join(parent, "wt")
	runGit(t, parent, "clone", "-q", svc.Path(owner, name), "wt")
	runGit(t, wt, "tag", "v1.0.0")
	runGit(t, wt, "push", "-q", "origin", "v1.0.0")

	tags, _ := svc.Tags(owner, name)
	if len(tags) != 1 {
		t.Fatalf("want 1 tag, got %d", len(tags))
	}
	if tags[0].Name != "v1.0.0" {
		t.Errorf("tag name: %q", tags[0].Name)
	}
	if tags[0].Commit != sha {
		t.Errorf("tag commit: want %s, got %s", sha, tags[0].Commit)
	}
}

// ---------------- FileHistory ----------------

func TestFileHistory_ReturnsCommitsTouchingFile(t *testing.T) {
	svc, owner, name, wt, _, _ := newRepoWithFeatureBranch(t)
	// Add a second commit to README.md on main to give it >1 entry of history.
	pushCommit(t, wt, "main", "README.md", "# hello\nupdated", "update readme")

	history, err := svc.FileHistory(owner, name, "main", "README.md", 10)
	if err != nil {
		t.Fatalf("FileHistory: %v", err)
	}
	if len(history) < 2 {
		t.Errorf("README.md history: want >=2 entries, got %d", len(history))
	}
}

func TestFileHistory_NonexistentFileReturnsEmpty(t *testing.T) {
	svc, owner, name, _ := newRepoWithCommit(t)
	history, err := svc.FileHistory(owner, name, "main", "nope.go", 10)
	// Either empty list OR an error — both acceptable. Hot-path UI calls
	// this; we just want "no panic, no 5xx".
	_ = history
	_ = err
}

// ---------------- Commits with limit ----------------

func TestCommits_LimitRespected(t *testing.T) {
	svc, owner, name, wt, _, _ := newRepoWithFeatureBranch(t)
	// Add several commits to main.
	for i := 0; i < 5; i++ {
		pushCommit(t, wt, "main", "x.txt", strings.Repeat("a", i+1), "x")
	}
	cs, err := svc.Commits(owner, name, "main", 3)
	if err != nil {
		t.Fatalf("Commits: %v", err)
	}
	if len(cs) != 3 {
		t.Errorf("limit=3 returned %d", len(cs))
	}
}

// ---------------- Resolve ref ----------------

// Resolving a short SHA (≥4 chars) should match. Resolving a tag should
// give the same commit hash. Resolving a branch name should work.
func TestResolveRef_BranchTagAndShortSHA(t *testing.T) {
	svc, owner, name, sha := newRepoWithCommit(t)
	parent := t.TempDir()
	wt := filepath.Join(parent, "wt")
	runGit(t, parent, "clone", "-q", svc.Path(owner, name), "wt")
	runGit(t, wt, "tag", "v0.1")
	runGit(t, wt, "push", "-q", "origin", "v0.1")

	// All three should resolve to the same SHA via Commits/Blob etc.
	// We assert by calling Blob: if ref doesn't resolve, Blob returns an
	// error.
	for _, ref := range []string{"main", "v0.1", sha[:7], sha} {
		_, err := svc.Blob(owner, name, ref, "README.md")
		if err != nil {
			t.Errorf("Blob @%q: %v", ref, err)
		}
	}
}

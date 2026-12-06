package git

import (
	"errors"
	"strings"
	"testing"
)

// Round 24 batch 3: direct UT for FileEdit / FileDelete / InitFirstCommit
// + the simple accessors (RootDir / IsEmpty / HasAnyRef / ListDir).
// These functions back the in-browser file editor, the "Init repo with
// README" flow, and the wiki + protections UIs.

// ---------------- accessors ----------------

func TestService_RootDir(t *testing.T) {
	root := t.TempDir()
	svc := New(root)
	if got := svc.RootDir(); got != root {
		t.Errorf("RootDir: got %q, want %q", got, root)
	}
}

// ---------------- IsEmpty / HasAnyRef ----------------

func TestIsEmpty_FreshInitIsEmpty(t *testing.T) {
	root := t.TempDir()
	svc := New(root)
	if err := svc.Init("alice", "fresh", "main"); err != nil {
		t.Fatalf("init: %v", err)
	}
	empty, err := svc.IsEmpty("alice", "fresh")
	if err != nil {
		t.Fatalf("IsEmpty: %v", err)
	}
	if !empty {
		t.Error("fresh repo not empty")
	}
}

func TestIsEmpty_AfterPushNotEmpty(t *testing.T) {
	svc, owner, name, _ := newRepoWithCommit(t)
	empty, err := svc.IsEmpty(owner, name)
	if err != nil {
		t.Fatalf("IsEmpty: %v", err)
	}
	if empty {
		t.Error("repo with commit reported as empty")
	}
}

func TestIsEmpty_UnknownRepoErrors(t *testing.T) {
	svc := New(t.TempDir())
	_, err := svc.IsEmpty("nobody", "nothing")
	if err == nil {
		t.Error("expected error on unknown repo")
	}
}

func TestHasAnyRef_FreshInitFalse(t *testing.T) {
	svc := New(t.TempDir())
	if err := svc.Init("alice", "fresh2", "main"); err != nil {
		t.Fatalf("init: %v", err)
	}
	any, err := svc.HasAnyRef("alice", "fresh2")
	if err != nil {
		t.Fatalf("HasAnyRef: %v", err)
	}
	if any {
		t.Error("fresh repo reported as having refs")
	}
}

func TestHasAnyRef_AfterPushTrue(t *testing.T) {
	svc, owner, name, _ := newRepoWithCommit(t)
	any, err := svc.HasAnyRef(owner, name)
	if err != nil {
		t.Fatalf("HasAnyRef: %v", err)
	}
	if !any {
		t.Error("repo with commit reported no refs")
	}
}

// ---------------- ListDir ----------------

func TestListDir_EmptyAndRoot(t *testing.T) {
	svc, owner, name, _ := newRepoWithCommit(t)
	// Root: contains README.md.
	got := svc.ListDir(owner, name, "main", "")
	var sawReadme bool
	for _, n := range got {
		if n == "README.md" {
			sawReadme = true
		}
	}
	if !sawReadme {
		t.Errorf("ListDir root: %v", got)
	}
}

func TestListDir_UnknownDirReturnsEmpty(t *testing.T) {
	svc, owner, name, _ := newRepoWithCommit(t)
	got := svc.ListDir(owner, name, "main", "no-such-dir")
	if len(got) != 0 {
		t.Errorf("unknown dir: %v", got)
	}
}

func TestListDir_UnknownRepoReturnsEmpty(t *testing.T) {
	svc := New(t.TempDir())
	got := svc.ListDir("nobody", "nothing", "main", "")
	if len(got) != 0 {
		t.Errorf("unknown repo: %v", got)
	}
}

// ---------------- InitFirstCommit ----------------

func TestInitFirstCommit_HappyPath(t *testing.T) {
	svc := New(t.TempDir())
	if err := svc.Init("alice", "ifc1", "main"); err != nil {
		t.Fatalf("init: %v", err)
	}
	sha, err := svc.InitFirstCommit("alice", "ifc1", "main",
		"README.md", "# hello\n", "Alice", "a@x.test", "init")
	if err != nil {
		t.Fatalf("InitFirstCommit: %v", err)
	}
	if len(sha) != 40 {
		t.Errorf("unexpected SHA length: %q", sha)
	}
	// Branches should now show main at the new SHA.
	branches, err := svc.Branches("alice", "ifc1")
	if err != nil {
		t.Fatalf("branches: %v", err)
	}
	if len(branches) != 1 || branches[0].Name != "main" {
		t.Errorf("branches: %+v", branches)
	}
	if branches[0].Commit != sha {
		t.Errorf("branch commit: %q vs SHA %q", branches[0].Commit, sha)
	}
}

func TestInitFirstCommit_RejectsBranchAlreadyExists(t *testing.T) {
	svc, owner, name, _ := newRepoWithCommit(t)
	_, err := svc.InitFirstCommit(owner, name, "main", "X.md", "x", "n", "n@n", "msg")
	if err == nil {
		t.Error("expected error: branch already exists")
	}
}

func TestInitFirstCommitFilesPublishesOnlyOneConcurrentCommit(t *testing.T) {
	svc := New(t.TempDir())
	if err := svc.Init("alice", "service", "main"); err != nil {
		t.Fatal(err)
	}
	type initialization struct {
		sha, readme string
		err         error
	}
	ready := make(chan struct{})
	results := make(chan initialization, 2)
	for _, content := range []string{"First service", "Second service"} {
		go func() {
			<-ready
			sha, err := svc.InitFirstCommitFiles(t.Context(), "alice", "service", "main", map[string]string{
				"README.md": content, "service.txt": content,
			}, "Alice", "alice@example.test", "Initialize service")
			results <- initialization{sha: sha, readme: content, err: err}
		}()
	}
	close(ready)
	var winner initialization
	var refused int
	for range 2 {
		result := <-results
		if errors.Is(result.err, ErrInitialBranchExists) {
			refused++
		} else if result.err != nil {
			t.Fatal(result.err)
		} else {
			winner = result
		}
	}
	if refused != 1 || winner.sha == "" {
		t.Fatalf("expected one published commit, refusals: %d", refused)
	}
	sha, err := svc.BranchCommit("alice", "service", "main")
	if err != nil || sha != winner.sha {
		t.Fatalf("actual head = %q, winner = %q, err = %v", sha, winner.sha, err)
	}
	if readme, err := svc.Blob("alice", "service", "main", "README.md"); err != nil || string(readme) != winner.readme {
		t.Fatalf("readme = %q, winner = %q, err = %v", readme, winner.readme, err)
	}
}

func TestInitFirstCommit_InvalidPath(t *testing.T) {
	svc := New(t.TempDir())
	if err := svc.Init("alice", "ifc-bad", "main"); err != nil {
		t.Fatalf("init: %v", err)
	}
	cases := []string{
		"",                  // empty
		"/abs/path",         // absolute
		"../escape",         // .. traversal
		"some/../../escape", // .. in middle
	}
	for _, p := range cases {
		_, err := svc.InitFirstCommit("alice", "ifc-bad", "main", p, "x", "n", "n@n", "msg")
		if err == nil {
			t.Errorf("path %q should error", p)
		}
	}
}

func TestInitFirstCommit_DefaultMessage(t *testing.T) {
	svc := New(t.TempDir())
	if err := svc.Init("alice", "ifc-dm", "main"); err != nil {
		t.Fatalf("init: %v", err)
	}
	// Empty message: defaults to "Initial commit".
	sha, err := svc.InitFirstCommit("alice", "ifc-dm", "main",
		"R.md", "x", "Alice", "a@x.test", "")
	if err != nil {
		t.Fatalf("InitFirstCommit: %v", err)
	}
	// Read commit subject back.
	commits, err := svc.Commits("alice", "ifc-dm", sha, 1)
	if err != nil {
		t.Fatalf("commits: %v", err)
	}
	if len(commits) != 1 || commits[0].Subject != "Initial commit" {
		t.Errorf("commit subject: %+v", commits)
	}
}

// ---------------- FileEdit ----------------

func TestFileEdit_UpdateExistingFile(t *testing.T) {
	svc, owner, name, _ := newRepoWithCommit(t)
	sha, err := svc.FileEdit(owner, name, "main",
		"README.md", "# updated content\n", "Alice", "a@x.test", "update README")
	if err != nil {
		t.Fatalf("FileEdit: %v", err)
	}
	if len(sha) != 40 {
		t.Errorf("SHA: %q", sha)
	}
	// Read the file back from the new SHA.
	content, err := svc.Blob(owner, name, sha, "README.md")
	if err != nil {
		t.Fatalf("read after edit: %v", err)
	}
	if !strings.Contains(string(content), "updated content") {
		t.Errorf("file content: %q", string(content))
	}
}

func TestFileEdit_AddNewFile(t *testing.T) {
	svc, owner, name, _ := newRepoWithCommit(t)
	sha, err := svc.FileEdit(owner, name, "main",
		"docs/new.md", "fresh\n", "Alice", "a@x.test", "add docs")
	if err != nil {
		t.Fatalf("FileEdit add: %v", err)
	}
	content, err := svc.Blob(owner, name, sha, "docs/new.md")
	if err != nil {
		t.Fatalf("read new file: %v", err)
	}
	if string(content) != "fresh\n" {
		t.Errorf("content: %q", string(content))
	}
}

func TestFileEdit_UnchangedContentCanCreateRevision(t *testing.T) {
	svc, owner, name, parent := newRepoWithCommit(t)
	sha, err := svc.FileEdit(owner, name, "main", "README.md", "# hello", "Alice", "a@x.test", "record revision")
	if err != nil {
		t.Fatal(err)
	}
	gotParent := strings.TrimSpace(runGit(t, svc.Path(owner, name), "rev-parse", sha+"^"))
	if gotParent != parent {
		t.Fatalf("revision parent = %s, want %s", gotParent, parent)
	}
}

func TestFileEdit_InvalidPath(t *testing.T) {
	svc, owner, name, _ := newRepoWithCommit(t)
	for _, p := range []string{"", "/abs", "../escape"} {
		_, err := svc.FileEdit(owner, name, "main", p, "x", "n", "n@n", "msg")
		if err == nil {
			t.Errorf("path %q should error", p)
		}
	}
}

func TestFileEdit_UnknownBranch(t *testing.T) {
	svc, owner, name, _ := newRepoWithCommit(t)
	_, err := svc.FileEdit(owner, name, "no-such-branch",
		"R.md", "x", "n", "n@n", "msg")
	if err == nil {
		t.Error("unknown branch should error")
	}
}

// ---------------- FileDelete ----------------

func TestFileDelete_HappyPath(t *testing.T) {
	svc, owner, name, _ := newRepoWithCommit(t)
	// Seed a second file so the working tree isn't empty after deletion
	// (go-git refuses to commit an empty working tree).
	if _, err := svc.FileEdit(owner, name, "main",
		"docs/keep.md", "keep\n", "Alice", "a@x.test", "seed keep"); err != nil {
		t.Fatalf("seed keep: %v", err)
	}
	sha, err := svc.FileDelete(owner, name, "main",
		"README.md", "Alice", "a@x.test", "rm README")
	if err != nil {
		t.Fatalf("FileDelete: %v", err)
	}
	// After delete the file is gone.
	_, err = svc.Blob(owner, name, sha, "README.md")
	if err == nil {
		t.Error("file still readable after delete")
	}
}

func TestFileDelete_NonExistentFile(t *testing.T) {
	svc, owner, name, _ := newRepoWithCommit(t)
	_, err := svc.FileDelete(owner, name, "main",
		"does-not-exist.md", "Alice", "a@x.test", "rm")
	if err == nil {
		t.Error("delete of non-existent should error")
	}
}

func TestFileDelete_DefaultMessage(t *testing.T) {
	svc, owner, name, _ := newRepoWithCommit(t)
	// Seed a second file so the tree isn't empty after delete.
	if _, err := svc.FileEdit(owner, name, "main",
		"docs/keep.md", "keep\n", "Alice", "a@x.test", "seed"); err != nil {
		t.Fatalf("seed: %v", err)
	}
	sha, err := svc.FileDelete(owner, name, "main",
		"README.md", "Alice", "a@x.test", "") // empty msg
	if err != nil {
		t.Fatalf("FileDelete: %v", err)
	}
	commits, _ := svc.Commits(owner, name, sha, 1)
	if len(commits) == 0 || !strings.HasPrefix(commits[0].Subject, "Delete ") {
		t.Errorf("default delete message: %+v", commits)
	}
}

// ---------------- FindFile ----------------

func TestFindFile_FoundReturnsContent(t *testing.T) {
	svc, owner, name, _ := newRepoWithCommit(t)
	body, found := svc.FindFile(owner, name, "main", "README.md")
	if !found {
		t.Error("README.md not found")
	}
	if !strings.Contains(string(body), "hello") {
		t.Errorf("content: %q", string(body))
	}
}

func TestFindFile_NotFoundReturnsFalse(t *testing.T) {
	svc, owner, name, _ := newRepoWithCommit(t)
	_, found := svc.FindFile(owner, name, "main", "no-such-file.txt")
	if found {
		t.Error("should report not found")
	}
}

func TestFindLicenseFile_FoundReturnsPath(t *testing.T) {
	svc, owner, name, _ := newRepoWithCommit(t)
	// Add a LICENSE file.
	if _, err := svc.FileEdit(owner, name, "main",
		"LICENSE", "MIT License\n", "Alice", "a@x.test", "add LICENSE"); err != nil {
		t.Fatalf("seed LICENSE: %v", err)
	}
	path, body, err := svc.FindLicenseFile(owner, name, "main")
	if err != nil {
		t.Fatalf("FindLicenseFile: %v", err)
	}
	if path != "LICENSE" {
		t.Errorf("path: %q", path)
	}
	if !strings.Contains(string(body), "MIT License") {
		t.Errorf("license body: %q", string(body))
	}
}

func TestFindLicenseFile_NoneReturnsEmptyPath(t *testing.T) {
	svc, owner, name, _ := newRepoWithCommit(t)
	path, body, err := svc.FindLicenseFile(owner, name, "main")
	if err != nil {
		t.Fatalf("FindLicenseFile: %v", err)
	}
	if path != "" || body != nil {
		t.Errorf("no-license: path=%q body=%v", path, body)
	}
}

func TestForkSnapshotBranch(t *testing.T) {
	const branch = "feature/updates"
	ref := NewForkSnapshotRef(42, branch)
	if got, shared := ForkSnapshotBranch(ref, 42); got != branch || shared {
		t.Fatalf("isolated ref %q returned %q, shared=%v", ref, got, shared)
	}
	if got, shared := ForkSnapshotBranch("refs/forks/42/"+branch, 42); got != branch || !shared {
		t.Fatalf("legacy ref returned %q, shared=%v", got, shared)
	}
	if got, _ := ForkSnapshotBranch(ref, 43); got != "" {
		t.Fatalf("ref for another repo was accepted: %q", got)
	}
}

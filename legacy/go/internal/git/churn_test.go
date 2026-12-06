package git

import (
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
	"time"
)

func TestFileChurn_CountsAndSorts(t *testing.T) {
	svc, owner, name, _ := newRepoWithCommit(t)
	wt := t.TempDir()
	if out, err := exec.Command("git", "clone", "-q", svc.Path(owner, name), wt).CombinedOutput(); err != nil {
		t.Fatalf("clone: %v\n%s", err, out)
	}
	commit := func(email, file, content string) {
		if err := writeFile(filepath.Join(wt, file), content); err != nil {
			t.Fatal(err)
		}
		runGit(t, wt, "add", ".")
		runGit(t, wt, "-c", "user.email="+email, "-c", "user.name="+strings.Split(email, "@")[0], "commit", "-qm", "edit "+file)
	}
	commit("a@x.com", "hot.go", "v1")
	commit("b@x.com", "hot.go", "v2")
	commit("a@x.com", "hot.go", "v3")
	commit("a@x.com", "cold.go", "v1")
	runGit(t, wt, "push", "-q", "origin", "main")

	got, err := svc.FileChurn(owner, name, "main", time.Now().Add(-24*time.Hour), 100)
	if err != nil {
		t.Fatalf("churn: %v", err)
	}
	if len(got) != 3 {
		t.Fatalf("want 3 paths, got %+v", got)
	}
	if got[0].Path != "hot.go" || got[0].Commits != 3 || got[0].Authors != 2 {
		t.Errorf("top row: %+v", got[0])
	}
	if got[0].LastModified.IsZero() {
		t.Error("last_modified not set")
	}
	// Ties sort by path ascending (ASCII: 'R' < 'c').
	if got[1].Path != "README.md" || got[2].Path != "cold.go" {
		t.Errorf("tie order: %+v", got[1:])
	}
}

func TestFileChurn_WindowAndCap(t *testing.T) {
	svc, owner, name, _ := newRepoWithCommit(t)
	got, err := svc.FileChurn(owner, name, "main", time.Now().Add(24*time.Hour), 100)
	if err != nil {
		t.Fatalf("churn: %v", err)
	}
	if len(got) != 0 {
		t.Errorf("future window should be empty, got %+v", got)
	}
	got, err = svc.FileChurn(owner, name, "main", time.Time{}, 1)
	if err != nil || len(got) != 1 {
		t.Errorf("cap=1: %v %+v", err, got)
	}
}

func TestFileChurn_MissingRepo(t *testing.T) {
	svc := New(t.TempDir())
	if _, err := svc.FileChurn("nobody", "nothing", "main", time.Time{}, 10); err == nil {
		t.Error("expected error for missing repo")
	}
}

package ci

import (
	"bytes"
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func TestWorkflowCacheArchiveRestoresFilesAndHome(t *testing.T) {
	workspace := t.TempDir()
	home, err := os.MkdirTemp(workspace, ".forge-cache-home-")
	if err != nil {
		t.Fatal(err)
	}
	if err := os.Mkdir(filepath.Join(home, ".npm"), 0o700); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(workspace, "run"), []byte("build"), 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(home, ".npm", "index"), []byte("dependency metadata"), 0o644); err != nil {
		t.Fatal(err)
	}
	paths, err := parseCachePaths("run\n~/.npm")
	if err != nil {
		t.Fatal(err)
	}
	var archive bytes.Buffer
	saved, err := packCache(t.Context(), &archive, workspace, home, paths)
	if err != nil || !saved {
		t.Fatalf("pack cache: %v, files present: %v", err, saved)
	}
	workTarget := t.TempDir()
	homeTarget, err := os.MkdirTemp(workTarget, ".forge-cache-home-")
	if err != nil {
		t.Fatal(err)
	}
	if err := unpackCache(t.Context(), bytes.NewReader(archive.Bytes()), workTarget, homeTarget, paths); err != nil {
		t.Fatal(err)
	}
	for name, want := range map[string]string{
		filepath.Join(workTarget, "run"):        "build",
		filepath.Join(homeTarget, ".npm/index"): "dependency metadata",
	} {
		if got, err := os.ReadFile(name); err != nil || string(got) != want {
			t.Errorf("read %s = %q (%v), want %q", name, got, err, want)
		}
	}
	info, err := os.Stat(filepath.Join(workTarget, "run"))
	if err != nil || info.Mode().Perm()&0o100 == 0 {
		t.Fatalf("restore lost executable bit: %v (%v)", info, err)
	}
}

func TestWorkflowCacheArchiveRespectsRequestedPaths(t *testing.T) {
	workspace := t.TempDir()
	if err := os.WriteFile(filepath.Join(workspace, "other-project"), []byte("different cache"), 0o600); err != nil {
		t.Fatal(err)
	}
	source, err := parseCachePaths("other-project")
	if err != nil {
		t.Fatal(err)
	}
	var archive bytes.Buffer
	if _, err := packCache(t.Context(), &archive, workspace, "", source); err != nil {
		t.Fatal(err)
	}
	expected, err := parseCachePaths("cache-directory")
	if err != nil {
		t.Fatal(err)
	}
	destination := t.TempDir()
	if err := unpackCache(t.Context(), bytes.NewReader(archive.Bytes()), destination, "", expected); err == nil {
		t.Fatal("unrelated cache paths were accepted")
	}
	files, err := os.ReadDir(destination)
	if err != nil || len(files) != 0 {
		t.Fatalf("failed restore changed the workspace: %v (%v)", files, err)
	}
}

func TestWorkflowCacheHashesMatchingLockfiles(t *testing.T) {
	workspace := t.TempDir()
	for name, body := range map[string]string{"go.sum": "lock-root", "note.txt": "irrelevant"} {
		if err := os.WriteFile(filepath.Join(workspace, name), []byte(body), 0o600); err != nil {
			t.Fatal(err)
		}
	}
	const expression = "go-${{ hashFiles('**/go.sum') }}"
	hash, err := resolveCacheHashes(t.Context(), workspace, expression)
	if err != nil || len(hash) != len("go-")+64 {
		t.Fatalf("resolved hash = %q (%v)", hash, err)
	}
	if err := os.WriteFile(filepath.Join(workspace, "go.sum"), []byte("revised"), 0o600); err != nil {
		t.Fatal(err)
	}
	revised, err := resolveCacheHashes(t.Context(), workspace, expression)
	if err != nil || hash == revised {
		t.Fatalf("revised lockfile hash = %q (%v), prior %q", revised, err, hash)
	}
	empty, err := resolveCacheHashes(t.Context(), workspace, "${{ hashFiles('no-match.lock') }}")
	if err != nil || strings.TrimSpace(empty) != "" {
		t.Fatalf("no matches generated a hash: %q (%v)", empty, err)
	}
}

func TestWorkflowCachePacksOnlyDirectPaths(t *testing.T) {
	workspace := t.TempDir()
	if err := os.Mkdir(filepath.Join(workspace, "source"), 0o700); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(workspace, "source", "data"), []byte("regular data"), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := os.Symlink("source", filepath.Join(workspace, "linked")); err != nil {
		t.Fatal(err)
	}
	for _, name := range []string{"linked", "linked/data"} {
		paths, err := parseCachePaths(name)
		if err != nil {
			t.Fatal(err)
		}
		var archive bytes.Buffer
		if saved, err := packCache(t.Context(), &archive, workspace, "", paths); err == nil || saved {
			t.Errorf("cache packed a linked path %q: %v (%v)", name, saved, err)
		}
	}
}

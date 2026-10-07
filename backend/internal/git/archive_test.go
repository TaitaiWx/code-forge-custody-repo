package git

import (
	"archive/tar"
	"archive/zip"
	"bytes"
	"compress/gzip"
	"io"
	"os"
	"path/filepath"
	"strings"
	"testing"
)

// Build a slightly richer repo than newRepoWithCommit — one nested dir,
// one executable, one symlink — so we can verify mode + symlink handling.
func newRichRepoForArchive(t *testing.T) (svc *Service, owner, name string, sha string) {
	t.Helper()
	root := t.TempDir()
	svc = New(root)
	owner, name = "alice", "rich"
	if err := svc.Init(owner, name, "main"); err != nil {
		t.Fatalf("init: %v", err)
	}
	wt := t.TempDir()
	runGit(t, wt, "init", "-q", "-b", "main")
	if err := writeFile(filepath.Join(wt, "README.md"), "# hello\n"); err != nil {
		t.Fatal(err)
	}
	if err := os.MkdirAll(filepath.Join(wt, "src", "lib"), 0o755); err != nil {
		t.Fatal(err)
	}
	if err := writeFile(filepath.Join(wt, "src", "lib", "index.ts"), "export const x = 1;\n"); err != nil {
		t.Fatal(err)
	}
	if err := os.MkdirAll(filepath.Join(wt, "bin"), 0o755); err != nil {
		t.Fatal(err)
	}
	if err := writeFile(filepath.Join(wt, "bin", "run.sh"), "#!/bin/sh\necho ok\n"); err != nil {
		t.Fatal(err)
	}
	if err := os.Chmod(filepath.Join(wt, "bin", "run.sh"), 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.Symlink("../src/lib/index.ts", filepath.Join(wt, "bin", "index.link")); err != nil {
		t.Fatal(err)
	}
	runGit(t, wt, "add", ".")
	runGit(t, wt, "-c", "user.email=t@t.com", "-c", "user.name=t", "commit", "-qm", "init")
	runGit(t, wt, "remote", "add", "origin", svc.Path(owner, name))
	runGit(t, wt, "push", "-q", "origin", "main")
	sha = strings.TrimSpace(runGit(t, wt, "rev-parse", "HEAD"))
	return
}

func TestWriteArchive_TarGz_ContainsExpectedEntries(t *testing.T) {
	svc, owner, name, sha := newRichRepoForArchive(t)

	var buf bytes.Buffer
	gotHash, _, err := svc.WriteArchive(owner, name, "main", ArchiveTarGz, &buf)
	if err != nil {
		t.Fatalf("WriteArchive: %v", err)
	}
	if gotHash.String() != sha {
		t.Errorf("returned hash = %s, want %s", gotHash.String(), sha)
	}

	entries := readTarGzEntries(t, buf.Bytes())

	prefix := "rich-" + sha[:7] + "/"
	expectFile := func(name string, want string, wantMode int64) {
		t.Helper()
		e, ok := entries[prefix+name]
		if !ok {
			t.Errorf("missing entry %s%s", prefix, name)
			return
		}
		if want != "" && string(e.body) != want {
			t.Errorf("%s body = %q, want %q", name, e.body, want)
		}
		if wantMode > 0 && e.mode != wantMode {
			t.Errorf("%s mode = %o, want %o", name, e.mode, wantMode)
		}
	}
	expectFile("README.md", "# hello\n", 0o644)
	expectFile("src/lib/index.ts", "export const x = 1;\n", 0o644)
	expectFile("bin/run.sh", "#!/bin/sh\necho ok\n", 0o755) // executable bit preserved

	// Symlink is stored as a symlink record, not a file body.
	for k, v := range entries {
		if strings.HasSuffix(k, "/bin/index.link") {
			if v.linkName != "../src/lib/index.ts" {
				t.Errorf("symlink target = %q, want ../src/lib/index.ts", v.linkName)
			}
			break
		}
	}
}

func TestWriteArchive_TarGz_PrefixMatchesGithubConvention(t *testing.T) {
	svc, owner, name, sha := newRichRepoForArchive(t)
	var buf bytes.Buffer
	if _, _, err := svc.WriteArchive(owner, name, "main", ArchiveTarGz, &buf); err != nil {
		t.Fatalf("WriteArchive: %v", err)
	}
	entries := readTarGzEntries(t, buf.Bytes())
	wantPrefix := "rich-" + sha[:7] + "/"
	for k := range entries {
		if !strings.HasPrefix(k, wantPrefix) {
			t.Errorf("entry %q does not start with %q (pnpm/npm extract layer depends on this)", k, wantPrefix)
		}
	}
}

func TestWriteArchive_ResolvesShortSHA(t *testing.T) {
	svc, owner, name, sha := newRichRepoForArchive(t)
	short := sha[:7]
	var buf bytes.Buffer
	gotHash, _, err := svc.WriteArchive(owner, name, short, ArchiveTarGz, &buf)
	if err != nil {
		t.Fatalf("WriteArchive(short sha): %v", err)
	}
	if gotHash.String() != sha {
		t.Errorf("short-sha lookup returned %s, want %s", gotHash.String(), sha)
	}
}

func TestWriteArchive_ResolvesFullSHA(t *testing.T) {
	svc, owner, name, sha := newRichRepoForArchive(t)
	var buf bytes.Buffer
	if _, _, err := svc.WriteArchive(owner, name, sha, ArchiveTarGz, &buf); err != nil {
		t.Fatalf("WriteArchive(full sha): %v", err)
	}
	// Just verify it produced bytes; content shape is covered above.
	if buf.Len() < 100 {
		t.Errorf("archive suspiciously small: %d bytes", buf.Len())
	}
}

func TestWriteArchive_RejectsBogusRef(t *testing.T) {
	svc, owner, name, _ := newRichRepoForArchive(t)
	var buf bytes.Buffer
	if _, _, err := svc.WriteArchive(owner, name, "no-such-ref", ArchiveTarGz, &buf); err == nil {
		t.Error("expected error for bogus ref")
	}
}

func TestWriteArchive_Zip(t *testing.T) {
	svc, owner, name, sha := newRichRepoForArchive(t)
	var buf bytes.Buffer
	if _, _, err := svc.WriteArchive(owner, name, "main", ArchiveZip, &buf); err != nil {
		t.Fatalf("WriteArchive(zip): %v", err)
	}
	zr, err := zip.NewReader(bytes.NewReader(buf.Bytes()), int64(buf.Len()))
	if err != nil {
		t.Fatalf("zip.NewReader: %v", err)
	}
	prefix := "rich-" + sha[:7] + "/"
	found := map[string]bool{}
	for _, f := range zr.File {
		found[f.Name] = true
	}
	for _, want := range []string{prefix + "README.md", prefix + "src/lib/index.ts", prefix + "bin/run.sh"} {
		if !found[want] {
			t.Errorf("zip missing %s; have: %v", want, mapKeys(found))
		}
	}
}

func TestWriteArchive_DeterministicForSameRef(t *testing.T) {
	// Tarballs of the same commit ref should be byte-identical across calls.
	// This is what ETag / content-addressed caching depends on: clients
	// pinning to a SHA expect the same blob every time.
	svc, owner, name, _ := newRichRepoForArchive(t)
	var a, b bytes.Buffer
	if _, _, err := svc.WriteArchive(owner, name, "main", ArchiveTarGz, &a); err != nil {
		t.Fatal(err)
	}
	if _, _, err := svc.WriteArchive(owner, name, "main", ArchiveTarGz, &b); err != nil {
		t.Fatal(err)
	}
	if !bytes.Equal(a.Bytes(), b.Bytes()) {
		t.Errorf("archive bytes differ between runs (len %d vs %d) — caching will mis-key", a.Len(), b.Len())
	}
}

// --- helpers ----------------------------------------------------------------

type tarEntry struct {
	body     []byte
	mode     int64
	linkName string
	typeflag byte
}

func readTarGzEntries(t *testing.T, data []byte) map[string]tarEntry {
	t.Helper()
	gz, err := gzip.NewReader(bytes.NewReader(data))
	if err != nil {
		t.Fatalf("gzip.NewReader: %v", err)
	}
	defer gz.Close()
	tr := tar.NewReader(gz)
	out := map[string]tarEntry{}
	for {
		hdr, err := tr.Next()
		if err == io.EOF {
			break
		}
		if err != nil {
			t.Fatalf("tar.Next: %v", err)
		}
		body, _ := io.ReadAll(tr)
		out[hdr.Name] = tarEntry{
			body:     body,
			mode:     hdr.Mode,
			linkName: hdr.Linkname,
			typeflag: hdr.Typeflag,
		}
	}
	return out
}

func mapKeys(m map[string]bool) []string {
	out := make([]string, 0, len(m))
	for k := range m {
		out = append(out, k)
	}
	return out
}

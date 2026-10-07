package githttp

import (
	"testing"

	gitsvc "github.com/fengwenxuan/forged/internal/git"
)

// ---------------- Archive helper functions ----------------

func TestParseGithubArchiveSpec_TarGz(t *testing.T) {
	t.Parallel()
	ref, format, ok := parseGithubArchiveSpec("main.tar.gz")
	if !ok || ref != "main" || format != gitsvc.ArchiveTarGz {
		t.Errorf("main.tar.gz: ref=%q format=%v ok=%v", ref, format, ok)
	}
}

func TestParseGithubArchiveSpec_Tgz(t *testing.T) {
	t.Parallel()
	ref, format, ok := parseGithubArchiveSpec("v1.tgz")
	if !ok || ref != "v1" || format != gitsvc.ArchiveTarGz {
		t.Errorf("v1.tgz: ref=%q format=%v ok=%v", ref, format, ok)
	}
}

func TestParseGithubArchiveSpec_Zip(t *testing.T) {
	t.Parallel()
	ref, format, ok := parseGithubArchiveSpec("feature-branch.zip")
	if !ok || ref != "feature-branch" || format != gitsvc.ArchiveZip {
		t.Errorf("zip: ref=%q format=%v ok=%v", ref, format, ok)
	}
}

func TestParseGithubArchiveSpec_DotInRef(t *testing.T) {
	t.Parallel()
	// "v1.2.3.tar.gz" → ref="v1.2.3", format=tar.gz
	ref, format, ok := parseGithubArchiveSpec("v1.2.3.tar.gz")
	if !ok || ref != "v1.2.3" || format != gitsvc.ArchiveTarGz {
		t.Errorf("v1.2.3.tar.gz: ref=%q format=%v ok=%v", ref, format, ok)
	}
}

func TestParseGithubArchiveSpec_Unknown(t *testing.T) {
	t.Parallel()
	_, _, ok := parseGithubArchiveSpec("main.bz2")
	if ok {
		t.Error("bz2 should not be recognized")
	}
}

func TestSanitizeFilenameRef_StripsSlashes(t *testing.T) {
	t.Parallel()
	got := sanitizeFilenameRef("refs/heads/main")
	if got != "refs-heads-main" {
		t.Errorf("got %q", got)
	}
}

func TestSanitizeFilenameRef_StripsNewlines(t *testing.T) {
	t.Parallel()
	got := sanitizeFilenameRef("a\r\nb")
	if got != "ab" {
		t.Errorf("CRLF: got %q", got)
	}
}

func TestSanitizeFilenameRef_StripsQuotes(t *testing.T) {
	t.Parallel()
	got := sanitizeFilenameRef(`v"1`)
	if got != "v1" {
		t.Errorf("got %q", got)
	}
}

func TestSanitizeFilenameRef_StripsNullBytes(t *testing.T) {
	t.Parallel()
	got := sanitizeFilenameRef("a\x00b")
	if got != "ab" {
		t.Errorf("null byte: got %q", got)
	}
}

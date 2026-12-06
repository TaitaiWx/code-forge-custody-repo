package git

import (
	"errors"
	"strings"
	"testing"

	gogit "github.com/go-git/go-git/v5"
	"github.com/go-git/go-git/v5/plumbing"
	"github.com/go-git/go-git/v5/plumbing/object"
)

// Pure-function UT for git package helpers. These functions are the
// foundation under every git operation in the platform — splitCommitMessage
// is run on every commit shown to a user; languageForExt drives the
// language stats badge; validPageName gates every wiki write; conflictHint
// is the error message a customer sees when a merge fails. A regression
// in any of these breaks a customer-visible surface immediately.

// ---------------- splitCommitMessage ----------------

func TestSplitCommitMessage_NoBody(t *testing.T) {
	subj, body := splitCommitMessage("fix typo")
	if subj != "fix typo" {
		t.Errorf("subject: %q", subj)
	}
	if body != "" {
		t.Errorf("body should be empty, got %q", body)
	}
}

func TestSplitCommitMessage_StandardSubjectAndBody(t *testing.T) {
	subj, body := splitCommitMessage("fix typo\n\nThis fixes the issue\nthat customers reported.\n")
	if subj != "fix typo" {
		t.Errorf("subject: %q", subj)
	}
	if !strings.HasPrefix(body, "This fixes") {
		t.Errorf("body: %q", body)
	}
	// Body should not have trailing newlines (TrimSpace runs).
	if strings.HasSuffix(body, "\n") {
		t.Errorf("body has trailing newline: %q", body)
	}
}

func TestSplitCommitMessage_TrailingNewlinesStripped(t *testing.T) {
	subj, body := splitCommitMessage("subject\n\n\n")
	if subj != "subject" {
		t.Errorf("trailing-newlines subject: %q", subj)
	}
	if body != "" {
		t.Errorf("trailing-newlines body: %q", body)
	}
}

func TestSplitCommitMessage_OnlyBlankLineNoBody(t *testing.T) {
	// "subject\n\n" with nothing after the blank line.
	subj, body := splitCommitMessage("subject\n\n")
	if subj != "subject" {
		t.Errorf("subj: %q", subj)
	}
	if body != "" {
		t.Errorf("body: %q (expected empty)", body)
	}
}

func TestSplitCommitMessage_Empty(t *testing.T) {
	subj, body := splitCommitMessage("")
	if subj != "" || body != "" {
		t.Errorf("empty msg: subj=%q body=%q", subj, body)
	}
}

func TestSplitCommitMessage_MultiParagraphBody(t *testing.T) {
	// Once the subject/body split happens at the first \n\n, the rest of
	// the body keeps its own paragraph breaks.
	subj, body := splitCommitMessage("subj\n\nfirst para\n\nsecond para")
	if subj != "subj" {
		t.Errorf("subj: %q", subj)
	}
	if !strings.Contains(body, "first para") || !strings.Contains(body, "second para") {
		t.Errorf("body lost paragraphs: %q", body)
	}
}

// ---------------- languageForExt ----------------

func TestLanguageForExt_CoreLanguages(t *testing.T) {
	cases := []struct{ ext, name, want string }{
		{".go", "main.go", "Go"},
		{".ts", "app.ts", "TypeScript"},
		{".tsx", "App.tsx", "TSX"},
		{".py", "main.py", "Python"},
		{".rs", "lib.rs", "Rust"},
		{".java", "Foo.java", "Java"},
		{".js", "index.js", "JavaScript"},
		{".mjs", "main.mjs", "JavaScript"},
		{".cjs", "boot.cjs", "JavaScript"},
		{".cpp", "x.cpp", "C++"},
		{".cc", "x.cc", "C++"},
		{".cxx", "x.cxx", "C++"},
		{".sh", "run.sh", "Shell"},
		{".yaml", "ci.yaml", "YAML"},
		{".yml", "ci.yml", "YAML"},
	}
	for _, c := range cases {
		got := languageForExt(c.ext, c.name)
		if got != c.want {
			t.Errorf("languageForExt(%q, %q) = %q, want %q", c.ext, c.name, got, c.want)
		}
	}
}

func TestLanguageForExt_UnknownReturnsEmpty(t *testing.T) {
	if got := languageForExt(".xyz", "foo.xyz"); got != "" {
		t.Errorf("unknown ext: want '', got %q", got)
	}
}

func TestLanguageForExt_FilenameOverride(t *testing.T) {
	// Dockerfile and Makefile have no extension but ARE recognized by
	// canonical filename.
	if got := languageForExt("", "Dockerfile"); got != "Dockerfile" {
		t.Errorf("Dockerfile name not recognized: %q", got)
	}
	if got := languageForExt("", "containerfile"); got != "Dockerfile" {
		t.Errorf("containerfile (lowercase variant) not recognized: %q", got)
	}
	if got := languageForExt("", "Makefile"); got != "Makefile" {
		t.Errorf("Makefile not recognized: %q", got)
	}
	if got := languageForExt("", "gnumakefile"); got != "Makefile" {
		t.Errorf("gnumakefile not recognized: %q", got)
	}
}

// ---------------- validPageName (wiki) ----------------

func TestValidPageName(t *testing.T) {
	good := []string{
		"Home",
		"Getting Started",
		"feature-x_v2",
		"123",
		"a",
	}
	for _, name := range good {
		if !validPageName(name) {
			t.Errorf("validPageName(%q): want true, got false", name)
		}
	}
	bad := []string{
		"",                       // empty
		"path/with/slash",        // path separator
		"name.with.dots",         // dots
		"q?ueery",                // special char
		"hash#tag",               // hash
		strings.Repeat("a", 129), // too long
	}
	for _, name := range bad {
		if validPageName(name) {
			t.Errorf("validPageName(%q): want false, got true", name)
		}
	}
}

// ---------------- conflictHint ----------------

func TestConflictHint_NoConflict(t *testing.T) {
	out := "Merge made by the 'recursive' strategy.\n a | 2 +-\n"
	got := conflictHint(out)
	if got != out {
		t.Errorf("no-conflict output altered: %q", got)
	}
}

func TestConflictHint_WithConflict(t *testing.T) {
	out := "CONFLICT (content): Merge conflict in foo.go\n"
	got := conflictHint(out)
	if !strings.Contains(got, "rebase your branch") {
		t.Errorf("conflict hint missing actionable suggestion: %q", got)
	}
	if !strings.Contains(got, out) {
		t.Errorf("conflict hint should append, not replace: %q", got)
	}
}

// ---------------- min ----------------

func TestMin(t *testing.T) {
	cases := []struct{ a, b, want int }{
		{1, 2, 1},
		{2, 1, 1},
		{0, 0, 0},
		{-5, 5, -5},
		{100, 100, 100},
	}
	for _, c := range cases {
		if got := min(c.a, c.b); got != c.want {
			t.Errorf("min(%d, %d) = %d, want %d", c.a, c.b, got, c.want)
		}
	}
}

// ---------------- mapErr ----------------

func TestMapErr_NilStaysNil(t *testing.T) {
	if mapErr(nil) != nil {
		t.Error("mapErr(nil) should return nil")
	}
}

func TestMapErr_RepositoryNotExists(t *testing.T) {
	got := mapErr(gogit.ErrRepositoryNotExists)
	if !errors.Is(got, ErrNotFound) {
		t.Errorf("mapErr(ErrRepositoryNotExists) = %v, want ErrNotFound", got)
	}
}

func TestMapErr_ReferenceNotFound(t *testing.T) {
	got := mapErr(plumbing.ErrReferenceNotFound)
	if !errors.Is(got, ErrNotFound) {
		t.Errorf("mapErr(ErrReferenceNotFound) = %v, want ErrNotFound", got)
	}
}

func TestMapErr_FileNotFound(t *testing.T) {
	got := mapErr(object.ErrFileNotFound)
	if !errors.Is(got, ErrNotFound) {
		t.Errorf("mapErr(ErrFileNotFound) = %v, want ErrNotFound", got)
	}
}

func TestMapErr_UnknownErrorIsPassedThrough(t *testing.T) {
	custom := errors.New("some unrelated error")
	if got := mapErr(custom); !errors.Is(got, custom) {
		t.Errorf("unrelated error was rewritten: %v", got)
	}
}

// ---------------- shouldSkipPath (indexer) ----------------

func TestShouldSkipPath_SkipDirs(t *testing.T) {
	skip := []string{
		"node_modules/foo.js",
		"vendor/x/y.go",
		"dist/index.html",
		"build/main.js",
		"target/release/x",
		".next/server.js",
		".cache/x",
		".venv/lib/python",
		"__pycache__/x.pyc",
		".idea/workspace.xml",
	}
	for _, p := range skip {
		if !shouldSkipPath(p) {
			t.Errorf("shouldSkipPath(%q): want true, got false", p)
		}
	}
}

func TestShouldSkipPath_NestedSkipDirs(t *testing.T) {
	// Nested matches: skip dir inside another path also gets skipped.
	cases := []string{
		"src/node_modules/x.js",
		"web/dist/index.html",
		"backend/vendor/golang/x.go",
	}
	for _, p := range cases {
		if !shouldSkipPath(p) {
			t.Errorf("nested skip dir not detected: %q", p)
		}
	}
}

func TestShouldSkipPath_SkipSuffixes(t *testing.T) {
	skip := []string{
		"app.min.js",
		"main.min.css",
		"bundle.map",
		"go.sum",
		"package-lock.json", // .json is NOT a skip suffix; this should NOT be skipped
	}
	// First 4 should be skipped, last one (json) should NOT be.
	for i, p := range skip {
		got := shouldSkipPath(p)
		want := i < 4
		if got != want {
			t.Errorf("shouldSkipPath(%q) = %v, want %v", p, got, want)
		}
	}
}

func TestShouldSkipPath_NormalFiles(t *testing.T) {
	keep := []string{
		"src/main.go",
		"README.md",
		"backend/internal/store/users.go",
		"web/src/App.tsx",
		"Dockerfile",
	}
	for _, p := range keep {
		if shouldSkipPath(p) {
			t.Errorf("normal file %q should NOT be skipped", p)
		}
	}
}

// ---------------- hexFingerprint (signature) ----------------

func TestHexFingerprint_UppercaseAndCorrectLength(t *testing.T) {
	// Mock a 20-byte SHA1 fingerprint.
	fp := []byte{0x12, 0x34, 0xAB, 0xCD, 0xEF, 0x00, 0xFF, 0x99,
		0x88, 0x77, 0x66, 0x55, 0x44, 0x33, 0x22, 0x11,
		0x01, 0x02, 0x03, 0x04}
	got := hexFingerprint(fp)
	if len(got) != 40 {
		t.Errorf("hex length: want 40, got %d", len(got))
	}
	// All uppercase: PGP fingerprints conventionally render uppercase.
	for _, r := range got {
		if r >= 'a' && r <= 'z' {
			t.Errorf("hexFingerprint produced lowercase: %q", got)
			break
		}
	}
	// Spot-check known mapping.
	if got[:4] != "1234" {
		t.Errorf("hex prefix: want '1234', got %q", got[:4])
	}
	if got[4:8] != "ABCD" {
		t.Errorf("hex 4:8: want 'ABCD', got %q", got[4:8])
	}
}

func TestHexFingerprint_EmptyInput(t *testing.T) {
	if got := hexFingerprint(nil); got != "" {
		t.Errorf("hexFingerprint(nil): want '', got %q", got)
	}
	if got := hexFingerprint([]byte{}); got != "" {
		t.Errorf("hexFingerprint(empty): want '', got %q", got)
	}
}

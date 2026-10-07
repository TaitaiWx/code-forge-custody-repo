package http

import (
	"io/fs"
	"os"
	"path/filepath"
	"regexp"
	"strings"
	"testing"
)

// publicHandlerSources returns a map from handler name → its full function
// body, scanned from every non-test *.go file in this package and its domain
// sub-packages. Keys are "<subpkg>.<Method>" for handlers in a sub-package
// (e.g. "repo.GetRepo") and the bare method name for the root package. Used
// by the style test below.
func publicHandlerSources() (map[string]string, error) {
	out := map[string]string{}
	funcRe := regexp.MustCompile(`(?ms)^func \(h \*Handler\) (\w+)\(.*?\n\}\n`)
	err := filepath.WalkDir(".", func(path string, e fs.DirEntry, err error) error {
		if err != nil {
			return err
		}
		if e.IsDir() || !strings.HasSuffix(e.Name(), ".go") || strings.HasSuffix(e.Name(), "_test.go") {
			return nil
		}
		src, err := os.ReadFile(path)
		if err != nil {
			return err
		}
		prefix := ""
		if dir := filepath.Dir(path); dir != "." {
			prefix = filepath.ToSlash(dir) + "."
		}
		for _, m := range funcRe.FindAllSubmatch(src, -1) {
			out[prefix+string(m[1])] = string(m[0])
		}
		return nil
	})
	return out, err
}

// containsBareU returns true when the handler body has `u := auth.FromContext(...)`
// followed by a reference to `u.ID` or `u.IsAdmin`. Public handlers must use
// uidFromAuth(r) instead — that helper tolerates nil and returns (0, false).
//
// We intentionally accept the pattern `if u := auth.FromContext(r.Context()); u != nil {`
// (an explicit nil check), so the regex looks specifically for the unsafe form:
// `u := auth.FromContext(...)` *followed by* a `u.ID` access without a `u != nil`
// guard intervening.
func containsBareU(body string) bool {
	// Find the variable assignment to u.
	if !regexp.MustCompile(`\bu := auth\.FromContext\(`).MatchString(body) {
		return false
	}
	// If there's a `u == nil` or `u != nil` check anywhere, assume the
	// handler is guarding properly. (This is a heuristic; the scenario
	// suite is the real backstop.)
	if regexp.MustCompile(`\bu\s*[!=]=\s*nil\b`).MatchString(body) {
		return false
	}
	// Otherwise, any subsequent u.ID / u.IsAdmin / u.Username is unsafe.
	return regexp.MustCompile(`\bu\.(ID|IsAdmin|Username|Email)\b`).MatchString(body)
}

// Style test: list every handler that we register in the public-route block
// of server.go, then assert their Go source does NOT
// dereference `auth.FromContext(...).ID` directly. Public handlers must use
// the nil-safe `httpx.UIDFromAuth` helper.
//
// This catches the future PR where someone adds a new public route and
// reaches for u.ID out of habit — before the scenario suite (or worse, a
// customer) has to find it.

func TestPublicHandlers_DoNotDereferenceUIDDirectly(t *testing.T) {
	t.Parallel()
	// Handlers wired into the public-route block (see server.go comments
	// "PUBLIC-REPO READS"). Add to this list when you add a public route.
	publicHandlers := []string{
		"repo.GetRepo",
		"repo.ListBranches",
		"repo.ListCommits",
		"repo.CommitDetail",
		"repo.Compare",
		"repo.Tree",
		"repo.Blob",
		"repo.FileHistory",
		"repo.Blame",
		"repo.LanguageStats",
		"repo.ListTags",
		"repo.ListReleases",
		"repo.GetRelease",
		"repo.ListRepoTopics",
		"repo.GetRepoLicense",
		"repo.ListContributors",
		"repo.ListIssueTemplates",
		"repo.GetPRTemplate",
		"repo.RepoActivity",
		"handleListPRs",
		"handleGetPR",
		"handleGetPRDiff",
		"handleListPRComments",
		"handleListIssues",
		"handleGetIssue",
		"handleListIssueComments",
		"handleListLabels",
		"handleListMilestones",
		"handleListReviewComments",
		"handleListReviews",
	}

	files, err := publicHandlerSources()
	if err != nil {
		t.Fatalf("scan handler files: %v", err)
	}

	for _, h := range publicHandlers {
		body, ok := files[h]
		if !ok {
			t.Errorf("public handler %s not found in source — registry drift", h)
			continue
		}
		// Look for `u.ID` or `u.IsAdmin` literals as bare field accesses on
		// what auth.FromContext returns. The safe pattern uses `uidFromAuth(r)`
		// and never names `u`.
		if containsBareU(body) {
			t.Errorf("handler %s reaches into u.ID / u.IsAdmin directly — use uidFromAuth(r) so anonymous callers don't panic", h)
		}
	}
}

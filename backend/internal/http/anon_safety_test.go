package http

import (
	"net/http/httptest"
	"os"
	"path/filepath"
	"regexp"
	"strings"
	"testing"
)

// publicHandlerSources returns a map from handler name → its full function
// body, scanned from every *.go file in this package. Used by the style
// test below.
func publicHandlerSources() (map[string]string, error) {
	out := map[string]string{}
	entries, err := os.ReadDir(".")
	if err != nil {
		return nil, err
	}
	funcRe := regexp.MustCompile(`(?ms)^func \(h \*Handler\) (\w+)\(.*?\n\}\n`)
	for _, e := range entries {
		if e.IsDir() || !strings.HasSuffix(e.Name(), ".go") || strings.HasSuffix(e.Name(), "_test.go") {
			continue
		}
		src, err := os.ReadFile(filepath.Join(".", e.Name()))
		if err != nil {
			return nil, err
		}
		for _, m := range funcRe.FindAllSubmatch(src, -1) {
			out[string(m[1])] = string(m[0])
		}
	}
	return out, nil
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

// Regression test for the Phase-7 customer-blocking bug:
// handleListReviews dereferenced auth.FromContext(r.Context()).ID without
// a nil guard. Anonymous callers hit it, the goroutine panicked, the
// recover middleware caught the panic but no response had been written,
// and curl reported "Empty reply from server".
//
// The fix was a `uidFromAuth(r)` helper that returns (0, false) when u is
// nil. This test pins that contract: calling uidFromAuth on a request with
// no authenticated user MUST return (0, false) instead of panicking.

func TestUIDFromAuth_NilUserReturnsZero(t *testing.T) {
	t.Parallel()
	r := httptest.NewRequest("GET", "/anything", nil)
	uid, isAdmin := uidFromAuth(r)
	if uid != 0 {
		t.Errorf("uid = %d, want 0 (no auth context attached)", uid)
	}
	if isAdmin {
		t.Errorf("isAdmin = true, want false")
	}
}

// Style test: list every handler that we register in the public-route block
// of server.go (lines 305-334), then assert their Go source does NOT
// dereference `auth.FromContext(...).ID` directly. Public handlers must use
// the nil-safe `uidFromAuth` helper.
//
// This catches the future PR where someone adds a new public route and
// reaches for u.ID out of habit — before the scenario suite (or worse, a
// customer) has to find it.

func TestPublicHandlers_DoNotDereferenceUIDDirectly(t *testing.T) {
	t.Parallel()
	// Handlers wired into the public-route block (see server.go comments
	// "PUBLIC-REPO READS"). Add to this list when you add a public route.
	publicHandlers := []string{
		"handleGetRepo",
		"handleListBranches",
		"handleListCommits",
		"handleCommitDetail",
		"handleCompare",
		"handleTree",
		"handleBlob",
		"handleFileHistory",
		"handleBlame",
		"handleLanguageStats",
		"handleListTags",
		"handleListReleases",
		"handleGetRelease",
		"handleListRepoTopics",
		"handleGetRepoLicense",
		"handleListContributors",
		"handleListIssueTemplates",
		"handleGetPRTemplate",
		"handleRepoActivity",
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


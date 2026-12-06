package http

import (
	"encoding/json"
	"net/http"
	"path/filepath"
	"testing"
)

// GET /branches and POST /pulls/:n/reviews/submit used to leak Go field
// names (Name, Commit, AuthorID, ...) into the API. Every response key must
// be snake_case like the rest of the API.
func TestAPI_BranchesAndReviewSubmitAreSnakeCase(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{"name": "sc", "is_private": false}, nil)
	_, featSHA := seedRealRepoWithBranch(t, filepath.Join(th.h.DataDir, "repos"), "alice", "sc")

	var branches []map[string]any
	if st := th.reqJSON("GET", "/api/repos/alice/sc/branches", sess, nil, &branches); st != http.StatusOK {
		t.Fatalf("branches: %d", st)
	}
	found := false
	for _, b := range branches {
		assertSnakeKeys(t, "branch", b, "name", "commit")
		if b["name"] == "feature" && b["commit"] == featSHA {
			found = true
		}
	}
	if !found {
		t.Errorf("feature branch with commit %s not in %v", featSHA, branches)
	}

	if st := th.reqJSON("POST", "/api/repos/alice/sc/prs", sess, map[string]any{
		"title": "feat", "source_branch": "feature", "target_branch": "main",
	}, nil); st >= 300 {
		t.Fatalf("create PR: %d", st)
	}
	status, body := th.req("POST", "/api/repos/alice/sc/pulls/1/reviews/submit", sess, map[string]any{
		"verdict": "comment", "body": "looks fine",
		"comments": []map[string]any{{"file": "FEAT.md", "line": 1, "side": "new", "body": "nit"}},
	})
	if status != http.StatusCreated {
		t.Fatalf("submit review: %d %s", status, body)
	}
	var out struct {
		Review   map[string]any   `json:"review"`
		Comments []map[string]any `json:"comments"`
	}
	if err := json.Unmarshal(body, &out); err != nil {
		t.Fatalf("decode: %v (%s)", err, body)
	}
	assertSnakeKeys(t, "review", out.Review)
	if len(out.Comments) != 1 {
		t.Fatalf("comments = %d, want 1 (%s)", len(out.Comments), body)
	}
	assertSnakeKeys(t, "review comment", out.Comments[0], "id", "author", "file", "line", "side", "body", "created_at")
	if out.Comments[0]["author"] != "alice" {
		t.Errorf("comment author = %v, want alice", out.Comments[0]["author"])
	}
}

// assertSnakeKeys fails if any key contains an uppercase letter, or a
// required key is missing.
func assertSnakeKeys(t *testing.T, what string, obj map[string]any, required ...string) {
	t.Helper()
	for k := range obj {
		for _, r := range k {
			if r >= 'A' && r <= 'Z' {
				t.Errorf("%s: key %q is not snake_case", what, k)
				break
			}
		}
	}
	for _, k := range required {
		if _, ok := obj[k]; !ok {
			t.Errorf("%s: missing key %q in %v", what, k, obj)
		}
	}
}

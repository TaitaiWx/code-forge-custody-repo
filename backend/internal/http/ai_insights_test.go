package http

import (
	"encoding/json"
	"net/http"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"

	gitsvc "github.com/fengwenxuan/forged/internal/git"
)

// Handler tests for the AI stale-PR nudge and risk-files endpoints. They run
// against a real on-disk repo and the mock OpenAI server from ai_harness_test.

// seedRiskRepo pushes a small history to owner/name: app.go churns 3 times
// without a test, lib.go churns twice with lib_test.go next to it, and a
// `feature` branch adds one more file for PR tests.
func seedRiskRepo(t *testing.T, reposDir, owner, name string) {
	t.Helper()
	svc := gitsvc.New(reposDir)
	if err := svc.Init(owner, name, "main"); err != nil {
		t.Fatalf("init: %v", err)
	}
	wt := t.TempDir()
	run := func(args ...string) {
		cmd := exec.Command("git", args...)
		cmd.Dir = wt
		if out, err := cmd.CombinedOutput(); err != nil {
			t.Fatalf("git %s: %v\n%s", strings.Join(args, " "), err, out)
		}
	}
	commit := func(file, content string) {
		full := filepath.Join(wt, file)
		if err := os.MkdirAll(filepath.Dir(full), 0o755); err != nil {
			t.Fatal(err)
		}
		if err := writeFileTree(full, content); err != nil {
			t.Fatal(err)
		}
		run("add", ".")
		run("-c", "user.email=t@t.com", "-c", "user.name=t", "commit", "-qm", "edit "+file)
	}
	run("init", "-q", "-b", "main")
	commit("app.go", "package app // v1\n")
	commit("app.go", "package app // v2\n")
	commit("app.go", "package app // v3\n")
	commit("lib.go", "package app // lib v1\n")
	commit("lib.go", "package app // lib v2\n")
	commit("lib_test.go", "package app\n")
	commit("node_modules/x/index.js", "skip me\n")
	run("remote", "add", "origin", svc.Path(owner, name))
	run("push", "-q", "origin", "main")
	run("checkout", "-q", "-b", "feature")
	commit("feature.go", "package app\n\nfunc F() {}\n")
	run("push", "-q", "origin", "feature")
}

func setupAIRepo(t *testing.T, mockResponse string) (*aiHarness, *session) {
	t.Helper()
	th := newTestHarnessWithAI(t, mockResponse)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{"name": "r", "is_private": false}, nil)
	seedRiskRepo(t, filepath.Join(th.h.dataDir, "repos"), "alice", "r")
	return th, sess
}

// ---------------- ai-nudge ----------------

func TestAINudgePR_HappyPath(t *testing.T) {
	t.Parallel()
	th, sess := setupAIRepo(t, `{"headline":"PR #1 idle","blocked_on":"reviewer","review_comment":"- please rebase","nudge_message":"@bob ping","next_action":"ping bob"}`)
	th.createUser("bob", "bobpass12345", false)
	if st := th.reqJSON("POST", "/api/repos/alice/r/prs", sess, map[string]any{
		"title": "Add feature", "source_branch": "feature", "target_branch": "main",
	}, nil); st >= 300 {
		t.Fatalf("create PR: %d", st)
	}
	th.req("POST", "/api/repos/alice/r/prs/1/reviewers", sess, map[string]any{"username": "bob"})

	status, body := th.req("POST", "/api/repos/alice/r/prs/1/ai-nudge", sess, map[string]any{"lang": "zh"})
	if status != http.StatusOK {
		t.Fatalf("ai-nudge: %d %s", status, body)
	}
	var out struct {
		Headline     string `json:"headline"`
		BlockedOn    string `json:"blocked_on"`
		NudgeMessage string `json:"nudge_message"`
		Model        string `json:"model"`
		Stats        struct {
			FilesChanged int `json:"files_changed"`
			Additions    int `json:"additions"`
			Reviewers    []struct {
				Username string `json:"username"`
				State    string `json:"state"`
			} `json:"reviewers"`
		} `json:"stats"`
	}
	if err := json.Unmarshal(body, &out); err != nil {
		t.Fatalf("decode: %v %s", err, body)
	}
	if out.Headline != "PR #1 idle" || out.BlockedOn != "reviewer" || out.NudgeMessage != "@bob ping" || out.Model != "mock-model" {
		t.Errorf("payload: %+v", out)
	}
	if out.Stats.FilesChanged != 1 || out.Stats.Additions != 3 {
		t.Errorf("diff stats: %+v", out.Stats)
	}
	if len(out.Stats.Reviewers) != 1 || out.Stats.Reviewers[0].Username != "bob" || out.Stats.Reviewers[0].State != "pending" {
		t.Errorf("reviewers: %+v", out.Stats.Reviewers)
	}
}

func TestAINudgePR_EmptyBodyAndClosedPR(t *testing.T) {
	t.Parallel()
	th, sess := setupAIRepo(t, `{"headline":"h"}`)
	th.reqJSON("POST", "/api/repos/alice/r/prs", sess, map[string]any{
		"title": "Add feature", "source_branch": "feature", "target_branch": "main",
	}, nil)
	// No body at all is accepted.
	if status, body := th.req("POST", "/api/repos/alice/r/prs/1/ai-nudge", sess, nil); status != http.StatusOK {
		t.Fatalf("no-body nudge: %d %s", status, body)
	}
	th.req("POST", "/api/repos/alice/r/prs/1/action", sess, map[string]any{"action": "close"})
	if status, _ := th.req("POST", "/api/repos/alice/r/prs/1/ai-nudge", sess, nil); status != http.StatusBadRequest {
		t.Errorf("closed PR nudge: want 400, got %d", status)
	}
}

func TestAINudgePR_NotFoundAndAnon(t *testing.T) {
	t.Parallel()
	th, sess := setupAIRepo(t, `{}`)
	if status, _ := th.req("POST", "/api/repos/alice/r/prs/99/ai-nudge", sess, nil); status != http.StatusNotFound {
		t.Errorf("missing PR: %d", status)
	}
	if status, _ := th.req("POST", "/api/repos/alice/r/prs/1/ai-nudge", nil, nil); status == http.StatusOK {
		t.Errorf("anon nudge allowed: %d", status)
	}
}

func TestAINudgePR_BadModelOutput(t *testing.T) {
	t.Parallel()
	th, sess := setupAIRepo(t, "not json at all")
	th.reqJSON("POST", "/api/repos/alice/r/prs", sess, map[string]any{
		"title": "Add feature", "source_branch": "feature", "target_branch": "main",
	}, nil)
	status, body := th.req("POST", "/api/repos/alice/r/prs/1/ai-nudge", sess, nil)
	if status != http.StatusInternalServerError || !strings.Contains(string(body), "parse AI nudge") {
		t.Errorf("bad model output: %d %s", status, body)
	}
}

// ---------------- ai/risk-files ----------------

func TestAIRiskFiles_HappyPath(t *testing.T) {
	t.Parallel()
	th, sess := setupAIRepo(t, `{"headline":"app.go is hot","picks":[{"path":"app.go","why_risky":"3 commits, no test","refactor_suggestion":"add app_test.go"},{"path":"ghost.go","why_risky":"x","refactor_suggestion":"y"}]}`)
	status, body := th.req("POST", "/api/repos/alice/r/ai/risk-files", sess, map[string]any{"days": 30, "lang": "en"})
	if status != http.StatusOK {
		t.Fatalf("risk-files: %d %s", status, body)
	}
	var out struct {
		Headline string `json:"headline"`
		Picks    []struct {
			Path string `json:"path"`
		} `json:"picks"`
		Files []struct {
			Path        string `json:"path"`
			Commits     int    `json:"commits"`
			HasTestPair bool   `json:"has_test_pair"`
		} `json:"files"`
		LookbackDays int `json:"lookback_days"`
	}
	if err := json.Unmarshal(body, &out); err != nil {
		t.Fatalf("decode: %v %s", err, body)
	}
	if out.Headline != "app.go is hot" || out.LookbackDays != 30 {
		t.Errorf("payload: %+v", out)
	}
	if len(out.Picks) != 1 || out.Picks[0].Path != "app.go" {
		t.Errorf("picks (hallucinated path must be dropped): %+v", out.Picks)
	}
	got := map[string]bool{}
	for _, f := range out.Files {
		got[f.Path] = f.HasTestPair
		if strings.HasPrefix(f.Path, "node_modules/") || strings.HasSuffix(f.Path, "_test.go") {
			t.Errorf("should be filtered: %s", f.Path)
		}
	}
	if len(out.Files) == 0 || out.Files[0].Path != "app.go" || out.Files[0].Commits != 3 {
		t.Errorf("files order: %+v", out.Files)
	}
	if hp, ok := got["app.go"]; !ok || hp {
		t.Errorf("app.go has_test_pair should be false: %+v", got)
	}
	if hp, ok := got["lib.go"]; !ok || !hp {
		t.Errorf("lib.go has_test_pair should be true: %+v", got)
	}
}

func TestAIRiskFiles_EmptyRepoSkipsModel(t *testing.T) {
	t.Parallel()
	th := newTestHarnessWithAI(t, "not json — must not be parsed")
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{"name": "empty", "is_private": false}, nil)
	status, body := th.req("POST", "/api/repos/alice/empty/ai/risk-files", sess, nil)
	if status != http.StatusOK || !strings.Contains(string(body), `"picks":[]`) {
		t.Errorf("empty repo: %d %s", status, body)
	}
}

func TestAIRiskFiles_PrivateRepoForbiddenForOthers(t *testing.T) {
	t.Parallel()
	th := newTestHarnessWithAI(t, `{}`)
	th.createUser("alice", "alicepass1234", false)
	th.createUser("eve", "evepass123456", false)
	alice := th.loginAs("alice", "alicepass1234")
	eve := th.loginAs("eve", "evepass123456")
	th.reqJSON("POST", "/api/repos", alice, map[string]any{"name": "secret", "is_private": true}, nil)
	if status, _ := th.req("POST", "/api/repos/alice/secret/ai/risk-files", eve, nil); status == http.StatusOK {
		t.Errorf("eve read private risk-files: %d", status)
	}
}

// ---------------- AI disabled ----------------

func TestAIInsights_DisabledReturns503(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{"name": "r", "is_private": false}, nil)
	for _, p := range []string{"/api/repos/alice/r/prs/1/ai-nudge", "/api/repos/alice/r/ai/risk-files"} {
		if status, _ := th.req("POST", p, sess, nil); status != http.StatusServiceUnavailable {
			t.Errorf("%s with AI disabled: %d", p, status)
		}
	}
}

// ---------------- pure helpers ----------------

func TestIsTestPath(t *testing.T) {
	t.Parallel()
	yes := []string{"a/b_test.go", "src/x.test.ts", "src/x.spec.tsx", "pkg/test_mod.py", "m_test.py", "FooTest.java", "web/__tests__/a.ts", "tests/helpers.rs"}
	no := []string{"a/b.go", "src/x.ts", "pkg/mod.py", "Foo.java", "contest.go"}
	for _, p := range yes {
		if !isTestPath(p) {
			t.Errorf("isTestPath(%q) = false", p)
		}
	}
	for _, p := range no {
		if isTestPath(p) {
			t.Errorf("isTestPath(%q) = true", p)
		}
	}
}

func TestTestPairCandidates(t *testing.T) {
	t.Parallel()
	cases := map[string]string{
		"pkg/a.go":                 "pkg/a_test.go",
		"m/x.py":                   "m/test_x.py",
		"src/c.tsx":                "src/c.test.tsx",
		"src/main/java/p/Foo.java": "src/test/java/p/FooTest.java",
		"lib/thing.rb":             "spec/thing_spec.rb",
	}
	for in, want := range cases {
		found := false
		for _, c := range testPairCandidates(in) {
			if c == want {
				found = true
			}
		}
		if !found {
			t.Errorf("testPairCandidates(%q) missing %q: %v", in, want, testPairCandidates(in))
		}
	}
	if testPairCandidates("README.md") != nil {
		t.Error("markdown should have no test pair")
	}
}

func TestPatchLineCounts(t *testing.T) {
	t.Parallel()
	add, del := patchLineCounts("--- a/x\n+++ b/x\n@@ -1 +1,2 @@\n-old\n+new\n+more\n ctx")
	if add != 2 || del != 1 {
		t.Errorf("counts: +%d -%d", add, del)
	}
}

package ci

import (
	"strings"
	"testing"
)

func TestTranslateUses_KnownActions(t *testing.T) {
	cases := []struct {
		uses     string
		with     map[string]string
		wantSubs []string
	}{
		{"actions/checkout@v4", nil, []string{"no-op"}},
		{"actions/setup-node@v4", map[string]string{"node-version": "20"}, []string{`NV="20"`, "nodejs.org"}},
		{"actions/setup-go@v5", map[string]string{"go-version": "1.22"}, []string{`GV="1.22"`, "go.dev/dl"}},
		{"actions/cache@v4", map[string]string{"path": "node_modules"}, []string{"would cache node_modules"}},
		{"actions/upload-artifact@v4", map[string]string{"name": "build", "path": "dist"}, []string{"NAME=\"build\"", "/api/ci/artifacts/${NAME}"}},
	}
	for _, c := range cases {
		got, ok := TranslateUses(c.uses, c.with)
		if !ok {
			t.Errorf("%s: ok=false", c.uses)
			continue
		}
		for _, s := range c.wantSubs {
			if !strings.Contains(got, s) {
				t.Errorf("%s: expected substring %q, got %q", c.uses, s, got)
			}
		}
	}
}

func TestTranslateUses_UnknownAction(t *testing.T) {
	got, ok := TranslateUses("foo/bar@v1", nil)
	if !ok {
		t.Fatalf("ok=false for non-actions ref")
	}
	if !strings.Contains(got, "exit 1") {
		t.Errorf("expected abort script, got %q", got)
	}
}

func TestEvalIf(t *testing.T) {
	ghc := GithubContext{EventName: "push", Ref: "refs/heads/main"}
	env := map[string]string{"FOO": "bar"}

	cases := []struct {
		expr string
		want bool
	}{
		{"", true},
		{"true", true},
		{"false", false},
		{"always()", true},
		{"success()", true},
		{"github.event_name == 'push'", true},
		{"github.event_name == 'pull_request'", false},
		{"github.ref == 'refs/heads/main'", true},
		{"env.FOO == 'bar'", true},
		{"env.FOO != 'baz'", true},
	}
	for _, c := range cases {
		got := EvalIf(c.expr, ghc, env, false)
		if got != c.want {
			t.Errorf("EvalIf(%q) = %v, want %v", c.expr, got, c.want)
		}
	}

	// Failure-aware
	if EvalIf("success()", ghc, env, true) != false {
		t.Error("success() should be false when last step failed")
	}
	if EvalIf("failure()", ghc, env, true) != true {
		t.Error("failure() should be true when last step failed")
	}
}

func TestApplyContext(t *testing.T) {
	ghc := GithubContext{
		EventName: "push", Ref: "refs/heads/main", SHA: "abc123",
		Repository: "alice/api", Actor: "alice", RunID: 42,
	}
	env := map[string]string{"BUILD_TAG": "v1.0"}
	got := ApplyContext("echo ${{ github.event_name }} ${{ github.sha }} ${{ env.BUILD_TAG }}", ghc, env)
	want := "echo push abc123 v1.0"
	if got != want {
		t.Errorf("got %q, want %q", got, want)
	}
}

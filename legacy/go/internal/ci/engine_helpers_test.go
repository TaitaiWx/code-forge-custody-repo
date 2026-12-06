package ci

import (
	"reflect"
	"testing"
)

// These tests cover the pure helpers underpinning Engine. They're the
// kind of function where a regression is easy to ship (one wrong index,
// one missing nil check) and cascades into hard-to-debug CI behavior:
// jobs that fan out wrong, matrix combos missing a variable, triggers
// matching when they shouldn't.

// workflowMatchesTrigger: per Triggers(), an empty `on:` clause defaults
// to ["push"] (so "no on" = "push only"). Explicit lists match exactly.
// "*" / "any" wildcards are documented escape hatches.
//
// Triggers() takes `any` and accepts string / []any / map[string]any.
// Build the input in each shape that real YAML produces.
func TestWorkflowMatchesTrigger(t *testing.T) {
	// Helper to build a Workflow.On from a []string list — wrap into []any
	// because that's what gopkg.in/yaml.v3 unmarshals YAML lists into.
	asAnyList := func(items ...string) any {
		out := make([]any, len(items))
		for i, s := range items {
			out[i] = s
		}
		return out
	}

	cases := []struct {
		name string
		on   any
		trig string
		want bool
	}{
		{"nil on defaults to push and matches push", nil, "push", true},
		{"nil on does NOT match manual", nil, "manual", false},
		{"string on=push matches push", "push", "push", true},
		{"string on=push rejects pull_request", "push", "pull_request", false},
		{"list [push,manual] matches manual", asAnyList("push", "manual"), "manual", true},
		{"list [push,manual] rejects schedule", asAnyList("push", "manual"), "schedule", false},
		{"wildcard * matches anything", asAnyList("*"), "anything", true},
		{"wildcard any matches schedule", asAnyList("any"), "schedule", true},
	}
	for _, c := range cases {
		wf := &Workflow{On: c.on}
		got := workflowMatchesTrigger(wf, c.trig)
		if got != c.want {
			t.Errorf("%s: got %v, want %v", c.name, got, c.want)
		}
	}
}

// expandNeeds: a job's `needs: [a, b, missing]` should yield only the
// names that exist in the workflow. A typo in `needs` shouldn't crash —
// it should simply not gate on the typo.
func TestExpandNeeds(t *testing.T) {
	wf := &Workflow{Jobs: map[string]Job{
		"build": {},
		"test":  {},
		"lint":  {},
	}}
	cases := []struct {
		name string
		need []string
		want []string
	}{
		{"single match", []string{"build"}, []string{"build"}},
		{"all match", []string{"build", "test", "lint"}, []string{"build", "test", "lint"}},
		{"typo dropped", []string{"build", "tset"}, []string{"build"}},
		{"all typos drop to empty", []string{"x", "y"}, []string{}},
		{"empty in empty out", []string{}, []string{}},
	}
	for _, c := range cases {
		job := Job{Needs: anySlice(c.need)}
		got := expandNeeds(job, wf)
		if !reflect.DeepEqual(got, c.want) {
			t.Errorf("%s: got %v, want %v", c.name, got, c.want)
		}
	}
}

// anySlice helps build a Job.Needs in the test without depending on its
// concrete type — the package's Job.NeedsList() handles both string and
// []string forms.
func anySlice(ss []string) any {
	if len(ss) == 0 {
		return nil
	}
	out := make([]any, len(ss))
	for i, s := range ss {
		out[i] = s
	}
	return out
}

// baseName strips the matrix-combo suffix "(key=val)" so job names group
// across matrix dimensions. Used by the UI to render "test" once with a
// fan-out, not three rows of "test (os=linux)" / "test (os=mac)" /
// "test (os=win)".
func TestBaseName(t *testing.T) {
	cases := []struct{ in, want string }{
		{"build", "build"},
		{"test (os=linux)", "test"},
		{"deploy (env=prod region=us)", "deploy"},
		{"weird name with spaces", "weird name with spaces"},
		{"(", "("},
		{"", ""},
	}
	for _, c := range cases {
		if got := baseName(c.in); got != c.want {
			t.Errorf("baseName(%q) = %q, want %q", c.in, got, c.want)
		}
	}
}

// splitCSV: empty → nil; trims whitespace; drops empties. A regression
// where empty strings sneak through breaks the runner-label match and
// causes a runner with empty-label to claim jobs it shouldn't.
func TestSplitCSV(t *testing.T) {
	cases := []struct {
		in   string
		want []string
	}{
		{"", nil},
		{"a", []string{"a"}},
		{"a,b,c", []string{"a", "b", "c"}},
		{"  a , b ,  c  ", []string{"a", "b", "c"}},
		// All-empty after trim still yields a non-nil empty slice (the
		// implementation pre-sizes via `make`). The contract callers rely
		// on is len() == 0, not nil-ness.
		{",,,", []string{}},
		{"x,,y", []string{"x", "y"}},
	}
	for _, c := range cases {
		got := splitCSV(c.in)
		if !reflect.DeepEqual(got, c.want) {
			t.Errorf("splitCSV(%q) = %v, want %v", c.in, got, c.want)
		}
	}
}

// comboFromKey reverses what the matrix-flattener produces. If this
// breaks, env vars don't substitute and `${{ matrix.os }}` lands in the
// shell script literally.
func TestComboFromKey(t *testing.T) {
	cases := []struct {
		key      string
		wantVars map[string]string
	}{
		{"", map[string]string{}},
		{"os=linux", map[string]string{"os": "linux"}},
		{"os=linux arch=amd64", map[string]string{"os": "linux", "arch": "amd64"}},
		// Malformed pieces are skipped, not panic'd.
		{"os=linux notakv arch=amd64", map[string]string{"os": "linux", "arch": "amd64"}},
		{"=novalue", map[string]string{}},
	}
	for _, c := range cases {
		got := comboFromKey(c.key)
		if got.Key != c.key {
			t.Errorf("comboFromKey(%q).Key = %q, want %q", c.key, got.Key, c.key)
		}
		if !reflect.DeepEqual(got.Vars, c.wantVars) {
			t.Errorf("comboFromKey(%q).Vars = %v, want %v", c.key, got.Vars, c.wantVars)
		}
	}
}

// nonEmpty: pick first non-empty string. Used as a default fallback in
// half a dozen places — if it ever returns "" when one of the inputs is
// non-empty, defaults silently disappear.
func TestNonEmpty(t *testing.T) {
	cases := []struct{ a, b, want string }{
		{"x", "y", "x"},
		{"", "y", "y"},
		{"x", "", "x"},
		{"", "", ""},
	}
	for _, c := range cases {
		if got := nonEmpty(c.a, c.b); got != c.want {
			t.Errorf("nonEmpty(%q,%q) = %q, want %q", c.a, c.b, got, c.want)
		}
	}
}

// mergeEnv pins how env propagates from workflow → job → matrix:
//   - base values flow through unchanged
//   - overrides win
//   - matrix `${{ matrix.X }}` substitution runs on override values
func TestMergeEnv(t *testing.T) {
	base := map[string]string{"FOO": "1", "BAR": "2"}
	overrides := map[string]string{"BAR": "overridden", "BAZ": "${{ matrix.os }}"}
	vars := map[string]string{"os": "linux"}

	got := mergeEnv(base, overrides, vars)

	if got["FOO"] != "1" {
		t.Errorf("base FOO lost: got %q", got["FOO"])
	}
	if got["BAR"] != "overridden" {
		t.Errorf("override BAR not applied: got %q", got["BAR"])
	}
	if got["BAZ"] != "linux" {
		t.Errorf("matrix subst failed: BAZ = %q, want linux", got["BAZ"])
	}
}

// mergeEnv mustn't mutate the input maps — they're shared across many
// jobs in a single pipeline.
func TestMergeEnv_DoesNotMutateInput(t *testing.T) {
	base := map[string]string{"X": "1"}
	overrides := map[string]string{"X": "2"}
	mergeEnv(base, overrides, nil)
	if base["X"] != "1" {
		t.Errorf("mergeEnv mutated base: X = %q", base["X"])
	}
	if overrides["X"] != "2" {
		t.Errorf("mergeEnv mutated overrides: X = %q", overrides["X"])
	}
}

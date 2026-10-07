package ci

import (
	"errors"
	"os/exec"
	"reflect"
	"sort"
	"strings"
	"testing"
)

// More pure-function UT for the CI engine. These are the helpers
// runPipeline / runJob / runStep depend on but that can be exercised
// without subprocess injection: mapRunsOn (runner-OS resolution),
// SubstSecrets (secret substitution in scripts), copyVars, envSlice,
// asExitError (error unwrap to detect exit codes), and more matrix
// expansion cases.

// ---------------- mapRunsOn ----------------

func TestMapRunsOn(t *testing.T) {
	cases := []struct{ in, want string }{
		// GitHub-style aliases all collapse to a concrete Docker image.
		{"ubuntu-latest", "ubuntu:24.04"},
		{"ubuntu-22.04", "ubuntu:24.04"},
		{"ubuntu-24.04", "ubuntu:24.04"},
		{"alpine-latest", "alpine:3.20"},
		{"alpine", "alpine:3.20"},
		// Empty input: default fallback (alpine, the smallest image).
		{"", "alpine:3.20"},
		// An already-concrete image name passes through unchanged.
		{"golang:1.26", "golang:1.26"},
		{"my-registry.example.com/custom:tag", "my-registry.example.com/custom:tag"},
	}
	for _, c := range cases {
		if got := mapRunsOn(c.in); got != c.want {
			t.Errorf("mapRunsOn(%q) = %q, want %q", c.in, got, c.want)
		}
	}
}

// ---------------- SubstSecrets ----------------

func TestSubstSecrets_ReplacesNamedSecrets(t *testing.T) {
	in := "echo $TOKEN && curl -H 'X: ${{ secrets.API_KEY }}'"
	out := SubstSecrets(in, map[string]string{"API_KEY": "abc123"})
	if !strings.Contains(out, "abc123") {
		t.Errorf("secret not substituted: %q", out)
	}
	// The original $TOKEN is shell, not a forge template — left as-is.
	if !strings.Contains(out, "$TOKEN") {
		t.Errorf("shell $VAR was rewritten: %q", out)
	}
}

func TestSubstSecrets_NoBracesVariantAlsoMatches(t *testing.T) {
	// Both `${{ secrets.X }}` and `${{secrets.X}}` should resolve.
	out := SubstSecrets("a${{ secrets.K }}b ${{secrets.K}}c",
		map[string]string{"K": "v"})
	if strings.Count(out, "v") != 2 {
		t.Errorf("both forms should resolve: %q", out)
	}
}

func TestSubstSecrets_EmptyMapNoop(t *testing.T) {
	in := "${{ secrets.X }}"
	if got := SubstSecrets(in, nil); got != in {
		t.Errorf("empty map should not modify: got %q", got)
	}
	if got := SubstSecrets(in, map[string]string{}); got != in {
		t.Errorf("empty map should not modify: got %q", got)
	}
}

func TestSubstSecrets_UnreferencedSecretsLeftAlone(t *testing.T) {
	// `secrets.UNKNOWN` not in map → leave template intact (so the
	// operator sees clearly which secret is missing rather than a
	// silent empty string).
	in := "${{ secrets.UNKNOWN }}"
	out := SubstSecrets(in, map[string]string{"DIFFERENT": "x"})
	if out != in {
		t.Errorf("unknown secret should be left as template: %q", out)
	}
}

// ---------------- copyVars ----------------

func TestCopyVars_DoesNotAliasOriginal(t *testing.T) {
	src := map[string]string{"a": "1", "b": "2"}
	dst := copyVars(src)
	dst["a"] = "MUTATED"
	if src["a"] != "1" {
		t.Errorf("copyVars aliased original: src[a]=%q", src["a"])
	}
}

func TestCopyVars_EmptyMap(t *testing.T) {
	got := copyVars(map[string]string{})
	if got == nil {
		t.Error("copyVars(empty) returned nil — caller can't assign safely")
	}
	if len(got) != 0 {
		t.Errorf("empty map yielded len=%d", len(got))
	}
}

func TestCopyVars_NilMap(t *testing.T) {
	// Defensive: nil input should not panic.
	got := copyVars(nil)
	if got == nil {
		t.Error("copyVars(nil) returned nil — must be assignable")
	}
}

// ---------------- envSlice ----------------

func TestEnvSlice_FormatAndDedup(t *testing.T) {
	got := envSlice(map[string]string{"FOO": "1", "BAR": "two"})
	sort.Strings(got)
	want := []string{"BAR=two", "FOO=1"}
	if !reflect.DeepEqual(got, want) {
		t.Errorf("envSlice = %v, want %v", got, want)
	}
}

func TestEnvSlice_EmptyInputEmptyOutput(t *testing.T) {
	got := envSlice(nil)
	if len(got) != 0 {
		t.Errorf("envSlice(nil): %v", got)
	}
	got = envSlice(map[string]string{})
	if len(got) != 0 {
		t.Errorf("envSlice({}): %v", got)
	}
}

// ---------------- asExitError ----------------

func TestAsExitError_DirectExitError(t *testing.T) {
	// `exec.Cmd.Run` returns *exec.ExitError when the subprocess exits
	// non-zero. asExitError must surface it.
	// We can construct a synthetic ExitError via a real failed command.
	cmd := exec.Command("/bin/sh", "-c", "exit 7")
	err := cmd.Run()
	if err == nil {
		t.Fatal("expected exit-7 to error")
	}
	var ex *exec.ExitError
	if !asExitError(err, &ex) {
		t.Errorf("asExitError didn't unwrap direct *exec.ExitError")
	}
	if ex.ExitCode() != 7 {
		t.Errorf("ExitCode: want 7, got %d", ex.ExitCode())
	}
}

func TestAsExitError_NonExitErrorReturnsFalse(t *testing.T) {
	plain := errors.New("not an exit error")
	var ex *exec.ExitError
	if asExitError(plain, &ex) {
		t.Error("asExitError returned true for plain error")
	}
}

func TestAsExitError_NilReturnsFalse(t *testing.T) {
	var ex *exec.ExitError
	if asExitError(nil, &ex) {
		t.Error("asExitError(nil) returned true")
	}
}

// ---------------- ExpandMatrix edge cases ----------------

// Empty Strategy → exactly one combo (the empty one).
func TestExpandMatrix_NoStrategyYieldsSingleEmptyCombo(t *testing.T) {
	j := Job{}
	combos := j.ExpandMatrix()
	if len(combos) != 1 {
		t.Fatalf("expected 1 combo for no-strategy, got %d", len(combos))
	}
	if combos[0].Key != "" {
		t.Errorf("empty-strategy combo key: want '', got %q", combos[0].Key)
	}
	if len(combos[0].Vars) != 0 {
		t.Errorf("empty-strategy combo vars: %v", combos[0].Vars)
	}
}

func TestExpandMatrix_SingleDimension(t *testing.T) {
	j := Job{Strategy: &Strategy{Matrix: map[string][]any{
		"go": {"1.25", "1.26"},
	}}}
	combos := j.ExpandMatrix()
	if len(combos) != 2 {
		t.Fatalf("expected 2 combos, got %d", len(combos))
	}
	seen := map[string]bool{}
	for _, c := range combos {
		seen[c.Vars["go"]] = true
	}
	if !seen["1.25"] || !seen["1.26"] {
		t.Errorf("missing one combo: %+v", combos)
	}
}

func TestExpandMatrix_Cartesian2x3(t *testing.T) {
	j := Job{Strategy: &Strategy{Matrix: map[string][]any{
		"os":      {"linux", "darwin"},
		"version": {1, 2, 3},
	}}}
	combos := j.ExpandMatrix()
	if len(combos) != 6 {
		t.Errorf("2x3 should yield 6 combos, got %d", len(combos))
	}
	// Every combo's Key is deterministic & sortable.
	// And every (os, version) pair appears exactly once.
	want := map[string]bool{}
	for _, o := range []string{"linux", "darwin"} {
		for _, v := range []string{"1", "2", "3"} {
			want["os="+o+" version="+v] = true
		}
	}
	got := map[string]bool{}
	for _, c := range combos {
		got[c.Key] = true
	}
	if !reflect.DeepEqual(want, got) {
		t.Errorf("combos missing or extra: want %v, got %v", want, got)
	}
}

func TestExpandMatrix_StringifiesNonStringValues(t *testing.T) {
	// YAML often produces []any with int / float / bool entries; the
	// expander must stringify them for the env-substitution to work.
	j := Job{Strategy: &Strategy{Matrix: map[string][]any{
		"v": {1, 2.5, true, "literal"},
	}}}
	combos := j.ExpandMatrix()
	if len(combos) != 4 {
		t.Fatalf("expected 4 combos, got %d", len(combos))
	}
	for _, c := range combos {
		if c.Vars["v"] == "" {
			t.Errorf("non-string value lost: %+v", c.Vars)
		}
	}
}

// ---------------- Job.NeedsList ----------------

func TestJob_NeedsList_StringForm(t *testing.T) {
	j := Job{Needs: "build"}
	got := j.NeedsList()
	if !reflect.DeepEqual(got, []string{"build"}) {
		t.Errorf("string form: %v", got)
	}
}

func TestJob_NeedsList_ListForm(t *testing.T) {
	j := Job{Needs: []any{"build", "lint"}}
	got := j.NeedsList()
	if !reflect.DeepEqual(got, []string{"build", "lint"}) {
		t.Errorf("list form: %v", got)
	}
}

func TestJob_NeedsList_NilAndEmpty(t *testing.T) {
	if got := (Job{Needs: nil}).NeedsList(); len(got) != 0 {
		t.Errorf("nil: %v", got)
	}
	if got := (Job{Needs: ""}).NeedsList(); len(got) != 0 {
		t.Errorf("empty string: %v", got)
	}
}

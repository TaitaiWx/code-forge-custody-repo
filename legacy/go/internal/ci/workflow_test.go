package ci

import (
	"fmt"
	"sort"
	"strings"
	"testing"
	"time"
)

func TestParseWorkflowMinimal(t *testing.T) {
	yaml := `
name: ci
on: [push]
jobs:
  test:
    image: alpine:3.20
    steps:
      - run: echo hi
`
	wf, err := ParseWorkflow([]byte(yaml))
	if err != nil {
		t.Fatalf("parse: %v", err)
	}
	if wf.Name != "ci" {
		t.Errorf("name: %q", wf.Name)
	}
	if len(wf.Jobs) != 1 {
		t.Errorf("expected 1 job, got %d", len(wf.Jobs))
	}
	trig := wf.Triggers()
	if len(trig) != 1 || trig[0] != "push" {
		t.Errorf("triggers: %v", trig)
	}
}

func TestParseWorkflowMissingJobsRejected(t *testing.T) {
	if _, err := ParseWorkflow([]byte("name: x\non: push\n")); err == nil {
		t.Error("expected error for missing jobs")
	}
	if _, err := ParseWorkflow([]byte("jobs:\n  empty: {}\n")); err == nil {
		t.Error("expected error for steps-less job")
	}
}

func TestParseWorkflowRejectsInvalidDependencyGraphs(t *testing.T) {
	for _, tc := range []struct{ name, content, errorText string }{
		{"unknown", "jobs:\n  build:\n    needs: missing\n    steps: [{run: echo build}]\n", "unknown job"},
		{"cycle", "jobs:\n  one:\n    needs: two\n    steps: [{run: echo one}]\n  two:\n    needs: one\n    steps: [{run: echo two}]\n", "cyclic"},
		{"non-string dependency", "jobs:\n  build:\n    needs: [false]\n    steps: [{run: echo build}]\n", "dependency name"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			_, err := ParseWorkflow([]byte(tc.content))
			if err == nil || !strings.Contains(err.Error(), tc.errorText) {
				t.Fatalf("error=%v, want %q", err, tc.errorText)
			}
		})
	}
}

func TestParseWorkflowBoundsTotalExpandedJobs(t *testing.T) {
	var data strings.Builder
	data.WriteString("jobs:\n")
	for i := range 5 {
		fmt.Fprintf(&data, "  build%d:\n    steps: [{run: echo build}]\n    strategy:\n      matrix:\n        version: [1, 2, 3, 4, 5, 6, 7, 8]\n        os: [1, 2, 3, 4, 5, 6, 7, 8]\n        runtime: [1, 2, 3, 4]\n", i)
	}
	_, err := ParseWorkflow([]byte(data.String()))
	if err == nil || !strings.Contains(err.Error(), "1024") {
		t.Fatalf("error=%v, want a 1024 expanded-job limit", err)
	}
}

func TestMatrixExpansion(t *testing.T) {
	yaml := `
jobs:
  test:
    strategy:
      matrix:
        go: ['1.25', '1.26']
        os: [ubuntu, alpine]
    steps:
      - run: echo "${{ matrix.go }} on ${{ matrix.os }}"
`
	wf, err := ParseWorkflow([]byte(yaml))
	if err != nil {
		t.Fatal(err)
	}
	combos := wf.Jobs["test"].ExpandMatrix()
	if len(combos) != 4 {
		t.Fatalf("expected 4 combos, got %d", len(combos))
	}
	keys := []string{}
	for _, c := range combos {
		keys = append(keys, c.Key)
	}
	sort.Strings(keys)
	want := []string{
		"go=1.25 os=alpine", "go=1.25 os=ubuntu",
		"go=1.26 os=alpine", "go=1.26 os=ubuntu",
	}
	for i, w := range want {
		if keys[i] != w {
			t.Errorf("combo %d: want %q got %q", i, w, keys[i])
		}
	}
}

func TestNoMatrixYieldsSingleEmptyCombo(t *testing.T) {
	wf, _ := ParseWorkflow([]byte(`
jobs:
  test:
    steps:
      - run: echo hi
`))
	combos := wf.Jobs["test"].ExpandMatrix()
	if len(combos) != 1 || combos[0].Key != "" {
		t.Errorf("expected single empty combo, got %+v", combos)
	}
}

func TestSubstMatrix(t *testing.T) {
	got := SubstMatrix("go ${{ matrix.go }} on ${{ matrix.os }}", map[string]string{"go": "1.26", "os": "alpine"})
	want := "go 1.26 on alpine"
	if got != want {
		t.Errorf("subst: want %q got %q", want, got)
	}
	if SubstMatrix("plain", map[string]string{"x": "y"}) != "plain" {
		t.Errorf("plain string changed")
	}
}

func TestNeedsList(t *testing.T) {
	wf, _ := ParseWorkflow([]byte(`
jobs:
  lint:
    steps: [{run: echo lint}]
  test:
    needs: [lint]
    steps: [{run: echo test}]
  deploy:
    needs: build
    steps: [{run: echo deploy}]
  build:
    steps: [{run: echo build}]
`))
	if !sameStrings(wf.Jobs["test"].NeedsList(), []string{"lint"}) {
		t.Errorf("test needs: %v", wf.Jobs["test"].NeedsList())
	}
	if !sameStrings(wf.Jobs["deploy"].NeedsList(), []string{"build"}) {
		t.Errorf("deploy needs: %v", wf.Jobs["deploy"].NeedsList())
	}
}

func TestCronMatchesEveryMinute(t *testing.T) {
	now := time.Date(2026, 4, 30, 12, 34, 56, 0, time.UTC)
	if !cronMatches("* * * * *", now) {
		t.Error("'* * * * *' should always match")
	}
}

func TestCronMatchesSpecificMinute(t *testing.T) {
	cases := []struct {
		expr string
		when time.Time
		want bool
	}{
		{"0 * * * *", time.Date(2026, 4, 30, 12, 0, 0, 0, time.UTC), true},
		{"0 * * * *", time.Date(2026, 4, 30, 12, 1, 0, 0, time.UTC), false},
		{"*/5 * * * *", time.Date(2026, 4, 30, 12, 5, 0, 0, time.UTC), true},
		{"*/5 * * * *", time.Date(2026, 4, 30, 12, 7, 0, 0, time.UTC), false},
		{"30 8-17 * * *", time.Date(2026, 4, 30, 9, 30, 0, 0, time.UTC), true},
		{"30 8-17 * * *", time.Date(2026, 4, 30, 18, 30, 0, 0, time.UTC), false},
	}
	for _, c := range cases {
		got := cronMatches(c.expr, c.when)
		if got != c.want {
			t.Errorf("cron(%q, %v): want %v got %v", c.expr, c.when.Format("15:04"), c.want, got)
		}
	}
}

func TestExtractSchedules(t *testing.T) {
	wf, _ := ParseWorkflow([]byte(`
on:
  schedule:
    - cron: '0 0 * * *'
    - cron: '*/15 * * * *'
jobs:
  x:
    steps: [{run: echo}]
`))
	out := extractSchedules(wf.On)
	sort.Strings(out)
	want := []string{"*/15 * * * *", "0 0 * * *"}
	if strings.Join(out, "|") != strings.Join(want, "|") {
		t.Errorf("schedules: %v", out)
	}
}

func sameStrings(a, b []string) bool {
	if len(a) != len(b) {
		return false
	}
	for i := range a {
		if a[i] != b[i] {
			return false
		}
	}
	return true
}

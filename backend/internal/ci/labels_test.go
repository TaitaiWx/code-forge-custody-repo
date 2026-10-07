package ci

import (
	"reflect"
	"sort"
	"testing"
)

// Labels() must accept both the bare-string and YAML-list forms of
// `runs-on:`, because both appear in real GitHub workflow files.

func TestJobLabels_StringForm(t *testing.T) {
	yaml := `
name: ci
on: [push]
jobs:
  build:
    runs-on: ubuntu-latest
    steps: [{run: ls}]
`
	wf, err := ParseWorkflow([]byte(yaml))
	if err != nil {
		t.Fatalf("parse: %v", err)
	}
	got := wf.Jobs["build"].Labels()
	want := []string{"ubuntu-latest"}
	if !reflect.DeepEqual(got, want) {
		t.Errorf("Labels() = %v, want %v", got, want)
	}
	if wf.Jobs["build"].IsSelfHosted() {
		t.Error("ubuntu-latest is hosted, IsSelfHosted should be false")
	}
}

func TestJobLabels_ListForm(t *testing.T) {
	yaml := `
name: ci
on: [push]
jobs:
  build:
    runs-on: [self-hosted, linux, x64]
    steps: [{run: ls}]
`
	wf, err := ParseWorkflow([]byte(yaml))
	if err != nil {
		t.Fatalf("parse: %v", err)
	}
	got := wf.Jobs["build"].Labels()
	sort.Strings(got)
	want := []string{"linux", "self-hosted", "x64"}
	if !reflect.DeepEqual(got, want) {
		t.Errorf("Labels() = %v, want %v", got, want)
	}
	if !wf.Jobs["build"].IsSelfHosted() {
		t.Error("expected IsSelfHosted=true for runs-on with self-hosted")
	}
}

func TestJobLabels_EmptyYieldsNil(t *testing.T) {
	yaml := `
name: ci
on: [push]
jobs:
  build:
    image: alpine:3.20
    steps: [{run: ls}]
`
	wf, err := ParseWorkflow([]byte(yaml))
	if err != nil {
		t.Fatalf("parse: %v", err)
	}
	if labels := wf.Jobs["build"].Labels(); len(labels) != 0 {
		t.Errorf("expected no labels, got %v", labels)
	}
	if wf.Jobs["build"].IsSelfHosted() {
		t.Error("no runs-on → not self-hosted")
	}
}

func TestJobRunsOnString_FallsBackToFirstLabel(t *testing.T) {
	yaml := `
name: ci
on: [push]
jobs:
  build:
    runs-on: [self-hosted, linux, x64]
    steps: [{run: ls}]
`
	wf, _ := ParseWorkflow([]byte(yaml))
	got := wf.Jobs["build"].RunsOnString()
	if got != "self-hosted" {
		t.Errorf("RunsOnString() for list form = %q, want %q", got, "self-hosted")
	}
}

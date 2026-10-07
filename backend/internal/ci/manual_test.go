package ci

import "testing"

func TestJobIsManual_RecognizesWhenManual(t *testing.T) {
	cases := []struct {
		when string
		want bool
	}{
		{"manual", true},
		{"Manual", true},   // case-insensitive
		{" manual ", true}, // whitespace tolerated
		{"on_success", false},
		{"always", false},
		{"", false}, // default
	}
	for _, c := range cases {
		j := Job{When: c.when}
		if j.IsManual() != c.want {
			t.Errorf("IsManual(%q) = %v, want %v", c.when, j.IsManual(), c.want)
		}
	}
}

func TestParseWorkflow_ManualGateOnJob(t *testing.T) {
	yaml := `
name: ci
on: [push]
jobs:
  build:
    image: alpine:3.20
    steps: [{run: echo build}]
  deploy_prod:
    image: alpine:3.20
    needs: [build]
    when: manual
    steps: [{run: echo deploy}]
`
	wf, err := ParseWorkflow([]byte(yaml))
	if err != nil {
		t.Fatalf("parse: %v", err)
	}
	if wf.Jobs["build"].IsManual() {
		t.Error("build should not be manual")
	}
	if !wf.Jobs["deploy_prod"].IsManual() {
		t.Error("deploy_prod should be manual (when: manual)")
	}
}

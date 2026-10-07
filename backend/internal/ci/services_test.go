package ci

import (
	"strings"
	"testing"
)

// Parser-level tests for the services: block. Engine-level integration tests
// (which actually start docker containers) are intentionally NOT here — those
// require a running docker daemon and would be flaky in CI; the existing
// `make integration-test` job covers that surface area.

func TestParseWorkflow_ServicesPostgres(t *testing.T) {
	yaml := `
name: ci
on: [push]
jobs:
  test:
    image: alpine:3.20
    services:
      postgres:
        image: postgres:15
        env:
          POSTGRES_PASSWORD: dev
          POSTGRES_DB: app
        ports:
          - "5432:5432"
      redis:
        image: redis:7
    steps:
      - run: pg_isready -h postgres -U postgres
`
	wf, err := ParseWorkflow([]byte(yaml))
	if err != nil {
		t.Fatalf("parse: %v", err)
	}
	job := wf.Jobs["test"]
	if len(job.Services) != 2 {
		t.Fatalf("services count = %d, want 2", len(job.Services))
	}
	pg := job.Services["postgres"]
	if pg.Image != "postgres:15" {
		t.Errorf("postgres.image = %q", pg.Image)
	}
	if pg.Env["POSTGRES_PASSWORD"] != "dev" {
		t.Errorf("postgres.env[POSTGRES_PASSWORD] = %q", pg.Env["POSTGRES_PASSWORD"])
	}
	if len(pg.Ports) != 1 || pg.Ports[0] != "5432:5432" {
		t.Errorf("postgres.ports = %v", pg.Ports)
	}
	rd := job.Services["redis"]
	if rd.Image != "redis:7" {
		t.Errorf("redis.image = %q", rd.Image)
	}
}

func TestParseWorkflow_NoServicesField(t *testing.T) {
	// A job without services: parses cleanly and leaves the field at nil/zero.
	// Critical because every existing workflow YAML in the wild predates this
	// feature and must keep working.
	yaml := `
name: ci
on: [push]
jobs:
  build:
    image: alpine:3.20
    steps:
      - run: echo no services
`
	wf, err := ParseWorkflow([]byte(yaml))
	if err != nil {
		t.Fatalf("parse: %v", err)
	}
	if got := wf.Jobs["build"].Services; got != nil {
		t.Errorf("expected nil Services, got %v", got)
	}
}

func TestParseWorkflow_ServicesOptionsAccepted(t *testing.T) {
	yaml := `
name: ci
on: [push]
jobs:
  test:
    image: alpine:3.20
    services:
      mysql:
        image: mysql:8
        env:
          MYSQL_ROOT_PASSWORD: root
        options: >-
          --health-cmd "mysqladmin ping" --health-interval 10s
    steps:
      - run: echo hi
`
	wf, err := ParseWorkflow([]byte(yaml))
	if err != nil {
		t.Fatalf("parse: %v", err)
	}
	opts := wf.Jobs["test"].Services["mysql"].Options
	if !strings.Contains(opts, "--health-cmd") {
		t.Errorf("options not parsed: %q", opts)
	}
}

func TestRandomToken_UniquePerCall(t *testing.T) {
	seen := map[string]bool{}
	for i := 0; i < 100; i++ {
		tok := randomToken(6)
		if len(tok) != 12 {
			t.Errorf("token %d wrong length: %q", i, tok)
		}
		if seen[tok] {
			t.Errorf("duplicate token: %q", tok)
		}
		seen[tok] = true
	}
}

.PHONY: all web backend build run dev test clean docker docker-run release self-test \
        integration-test migration-test lint vuln ci-local

ROOT := $(CURDIR)
BACKEND_DIST := $(ROOT)/backend/internal/web/dist
# Version pulled from `git describe`. Falls back to `dev` if not in a git tree.
VERSION ?= $(shell git -C $(ROOT) describe --tags --always --dirty 2>/dev/null || echo dev)
LDFLAGS := -s -w -X github.com/fengwenxuan/forged/internal/version.Version=$(VERSION)

all: backend

# Build frontend (Vite -> dist) and copy into backend embed dir.
# Preserves the .gitkeep so the dir stays committed when assets are gitignored.
web:
	cd web && pnpm install --silent && pnpm build
	rm -rf $(BACKEND_DIST)/assets
	rm -f $(BACKEND_DIST)/index.html
	mkdir -p $(BACKEND_DIST)
	touch $(BACKEND_DIST)/.gitkeep
	cp -r web/dist/. $(BACKEND_DIST)/

# Build the single binary. Depends on web/dist already being populated.
backend:
	cd backend && go build -ldflags="$(LDFLAGS)" -o $(ROOT)/forged ./cmd/forged

# Full build: web + backend.
build: web backend

# Run the full Go test suite, same flags as CI. -timeout is per package
# binary; the slowest packages finish in well under a minute under -race
# on a laptop (store tests copy a pre-migrated template DB and hash
# passwords with cheap test-only argon2 params), so 8m is generous headroom.
test:
	cd backend && go test -race -timeout 8m ./...

# Smoke test: spin the binary up against a temp dir and ping /api/health.
self-test: backend
	$(ROOT)/forged self-test

# Run k6 load test against a local instance. Requires k6 + FORGED_PAT env.
#   make benchmark BASE_URL=http://localhost:8080 FORGED_PAT=fpat_xxx
benchmark:
	@which k6 >/dev/null || (echo "install k6: brew install k6 / apt install k6"; exit 1)
	k6 run --vus 25 --duration 30s $(ROOT)/scripts/loadtest/api.js

# Concurrent git-push stress test. Set REPO_URL.
#   make stress-git REPO_URL='http://admin:fpat_xxx@localhost:8080/admin/loadtest.git'
stress-git:
	$(ROOT)/scripts/loadtest/git_push.sh "$(REPO_URL)" 10 5

# Cross-compile release binaries for linux+darwin (amd64+arm64).
# Output: dist/forged-<VERSION>-<os>-<arch> + SHA256SUMS.
release:
	$(ROOT)/scripts/release.sh

# One-shot: init and serve a local instance under ./_data
run: build
	mkdir -p _data
	test -f _data/forged.db || $(ROOT)/forged init --data-dir=_data
	$(ROOT)/forged serve --data-dir=_data

# Frontend dev server (proxies /api to localhost:8080).
dev:
	cd web && pnpm dev

# Build the docker image.
docker:
	docker build -t forged:local .

# Run via docker compose (init then up).
docker-run:
	docker compose build
	docker compose run --rm forged init -admin admin -email admin@example.com || true
	docker compose up -d
	@echo "forged is starting on http://localhost:8080 (and ssh on :2222)"

clean:
	rm -rf $(BACKEND_DIST) web/dist web/node_modules $(ROOT)/forged _data

# Run the end-to-end integration test: starts a fresh binary on random ports,
# walks auth → repo create → git push → PR create → PR comment → clean shutdown.
# Linux-validated in CI. See scripts/integration-test.sh for the assertions.
integration-test: backend
	BINARY=$(ROOT)/forged $(ROOT)/scripts/integration-test.sh

# Scenario tests — multi-actor user journeys exercised against a real binary.
# Catches the class of bug unit tests miss: "anon visitor hits public repo
# and the API returns 401" / "JSON DTOs leak Go field names" / "handler panics
# on nil user". 31 assertions across 7 journeys. See scripts/scenarios.sh.
scenarios: backend
	BINARY=$(ROOT)/forged $(ROOT)/scripts/scenarios.sh

# CLI smoke tests — exercise every admin subcommand (user add/list/passwd/
# disable/enable/quota/delete, repo list/archive, audit tail, backup,
# restore, doctor, version) against a real binary. Catches operator-facing
# regressions that API and UI tests never touch: quota-string parsing,
# password minimum enforced via the non-tty stdin path, backup tarball
# refusing to overwrite a populated data dir, etc.
cli-smoke: backend
	BINARY=$(ROOT)/forged $(ROOT)/scripts/cli-smoke.sh

# CLI smoke with subprocess coverage — builds a `-cover` instrumented
# binary, runs the smoke suite against it, then exports a coverage
# profile. Resulting profile can be merged with `go test -cover` output
# via `go tool covdata textfmt`. Without this target, `cmd/forged`
# coverage stays at ~1.6% because the subprocess fork is invisible to
# parent `go test -cover`.
#   make cli-smoke-cover && go tool covdata percent -i=/tmp/cli-cov
cli-smoke-cover:
	@rm -rf /tmp/cli-cov && mkdir -p /tmp/cli-cov
	CLI_COVER_DIR=/tmp/cli-cov $(ROOT)/scripts/cli-smoke.sh
	@echo "==> coverage written to /tmp/cli-cov; view with:"
	@echo "    go tool covdata percent -i=/tmp/cli-cov"
	@echo "    go tool covdata textfmt -i=/tmp/cli-cov -o cli-coverage.out"

# Run migration safety tests only (faster feedback during schema work).
# Covers: clean apply, idempotent re-apply, canary data survival, step-by-step apply.
migration-test:
	cd backend && go test -race -timeout 5m -run 'TestMigration' ./internal/store/...

# Run golangci-lint with the project config. Fail fast on any new warning.
#   make lint                         # full backend
#   make lint LINT_ARGS='--fix'       # auto-fix what's fixable
lint:
	@which golangci-lint >/dev/null || (echo "install: brew install golangci-lint, or see https://golangci-lint.run/welcome/install/"; exit 1)
	cd backend && golangci-lint run --timeout 5m $(LINT_ARGS)

# Run govulncheck against the backend. Fails on any CVE in a reachable code path.
vuln:
	@which govulncheck >/dev/null || go install golang.org/x/vuln/cmd/govulncheck@latest
	cd backend && govulncheck ./...

# Mimic CI locally: run every check the CI workflow runs. Use this before pushing
# to catch failures before they cost you a CI roundtrip.
#
# Note: cli-smoke-cover supersedes cli-smoke. It runs the same suite against a
# -cover-instrumented binary AND saves the coverage profile to /tmp/cli-cov so
# the post-step prints a real cmd/forged number instead of the misleading 1.6%
# you get from `go test -cover` (which can't see subprocess invocations).
ci-local: lint vuln migration-test test integration-test scenarios cli-smoke-cover
	@echo "==> cmd/forged subprocess coverage:"
	@go tool covdata percent -i=/tmp/cli-cov 2>/dev/null | grep -E '(forged|total)' || true
	@echo "✓ all local CI checks passed"

# Build the user-facing forge CLI (separate binary from forged server).
forge:
	cd backend && go build -ldflags="$(LDFLAGS)" -o $(ROOT)/forge ./cmd/forge


.PHONY: all web web-dist backend build run dev test clean docker docker-run release self-test forge runner \
        integration-test go-integration-test scenarios go-scenarios cli-smoke cli-smoke-cover migration-test migration-postgres-test lint vuln ci-local \
        rust-build go-build go-web go-assets go-backend go-test go-migration-test go-lint go-vuln go-ci-local

ROOT := $(CURDIR)
GO_COMPAT_DIR := legacy/go
GO_COMPAT_WEB_DIST := $(GO_COMPAT_DIR)/internal/web/dist
GO_COMPAT_ASSETS := $(wildcard resources/migrations/*.sql resources/migrations/postgres/*.sql) \
                    resources/api/openapi.json resources/api/swagger.html resources/systemd/forged.service
GO_COMPAT_BIN := $(ROOT)/forged-go-compat
# Version pulled from `git describe`. Falls back to `dev` if not in a git tree.
VERSION ?= $(shell git -C $(ROOT) describe --tags --always --dirty 2>/dev/null || echo dev)
LDFLAGS := -s -w -X github.com/fengwenxuan/forged/internal/version.Version=$(VERSION)
RUST_TARGET_DIR := $(if $(CARGO_TARGET_DIR),$(CARGO_TARGET_DIR),$(ROOT)/backend/target)
RUST_BIN_DIR := $(RUST_TARGET_DIR)/$(if $(CARGO_BUILD_TARGET),$(CARGO_BUILD_TARGET)/)release
RUST_BUILD = FORGED_VERSION="$(VERSION)" CARGO_TARGET_DIR="$(RUST_TARGET_DIR)" cargo build --locked --release --manifest-path backend/Cargo.toml

all: build

backend: build

build: rust-build
	install -m 0755 "$(RUST_BIN_DIR)/forged" "$(ROOT)/forged"

rust-build: web-dist
	FORGED_REQUIRE_WEB_ASSETS=1 $(RUST_BUILD) --workspace

web-dist:
	cd web && pnpm install --frozen-lockfile --silent && pnpm build

web: web-dist

# Populate the embed directory used by the historical Go server.
go-web: web-dist
	rm -rf "$(GO_COMPAT_WEB_DIST)/assets"
	rm -f "$(GO_COMPAT_WEB_DIST)/index.html"
	mkdir -p "$(GO_COMPAT_WEB_DIST)"
	touch "$(GO_COMPAT_WEB_DIST)/.gitkeep"
	cp -r web/dist/. "$(GO_COMPAT_WEB_DIST)/"

# Go embeds only files within its own module. Prepare its local copies of the shared assets.
go-assets: $(addprefix $(GO_COMPAT_DIR)/,$(GO_COMPAT_ASSETS))

$(GO_COMPAT_DIR)/resources/%: resources/%
	install -d "$(@D)"
	install -m 0644 "$<" "$@"

# Go compatibility build for the manual legacy regression workflow.
go-backend: go-assets
	cd "$(GO_COMPAT_DIR)" && go build -ldflags="$(LDFLAGS)" -o "$(GO_COMPAT_BIN)" ./cmd/forged

go-build: go-web
	$(MAKE) go-backend

test:
	cd backend && cargo test --locked --workspace

go-test: go-assets
	cd "$(GO_COMPAT_DIR)" && go test -race -timeout 8m ./...

# Smoke test: start the built application with a fresh SQLite database.
self-test: build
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

# Build the Rust release binaries for the current host.
# Output: dist/<component>-rust-<VERSION>-<os>-<arch> + SHA256SUMS-rust.
release:
	$(ROOT)/scripts/release.sh

# Start a local instance under ./_data. First run opens the setup wizard.
run: build
	FORGED_HTTP_ADDR="$${FORGED_HTTP_ADDR:-127.0.0.1:8080}" \
	  FORGED_SSH_ADDR="$${FORGED_SSH_ADDR:-127.0.0.1:2222}" \
	  "$(ROOT)/forged" serve --data-dir=_data --migrate

# Frontend dev server (proxies /api to localhost:8080).
dev:
	cd web && pnpm dev

# Build the docker image.
docker:
	docker build -t forged:rust-local .

# Start Compose and wait for readiness. First run opens the setup wizard.
docker-run:
	docker compose up -d --build --wait
	@echo "forged is available at http://localhost:8080 (SSH on :2222)"

clean:
	rm -rf "$(GO_COMPAT_WEB_DIST)/assets" web/dist web/node_modules
	rm -rf "$(GO_COMPAT_DIR)/resources/migrations" "$(GO_COMPAT_DIR)/resources/api" "$(GO_COMPAT_DIR)/resources/systemd"
	rm -f "$(GO_COMPAT_WEB_DIST)/index.html" web/tsconfig.tsbuildinfo forged forge forged-runner forged-cover "$(GO_COMPAT_BIN)"

# Run the end-to-end integration test: starts a fresh binary on random ports,
# walks auth → repo create → git push → PR create → PR comment → clean shutdown.
# See scripts/integration-test.sh for the assertions.
integration-test: build
	FORGED_TEST_RUNTIME=rust BINARY="$(ROOT)/forged" $(ROOT)/scripts/integration-test.sh

go-integration-test: go-build
	FORGED_TEST_RUNTIME=go BINARY="$(GO_COMPAT_BIN)" $(ROOT)/scripts/integration-test.sh

# Exercise repository and CI journeys against the Rust application.
scenarios: build
	FORGED_TEST_RUNTIME=rust BINARY="$(ROOT)/forged" "$(ROOT)/scripts/scenarios.sh"

go-scenarios: go-build
	FORGED_TEST_RUNTIME=go BINARY="$(GO_COMPAT_BIN)" "$(ROOT)/scripts/scenarios.sh"

# Exercise the Rust operator CLI against a disposable SQLite installation.
cli-smoke: build
	FORGED_TEST_RUNTIME=rust BINARY="$(ROOT)/forged" "$(ROOT)/scripts/cli-smoke.sh"

# CLI smoke with subprocess coverage — builds a `-cover` instrumented
# binary, runs the smoke suite against it, then exports a coverage
# profile. Resulting profile can be merged with `go test -cover` output
# via `go tool covdata textfmt`. Without this target, `cmd/forged`
# coverage stays at ~1.6% because the subprocess fork is invisible to
# parent `go test -cover`.
#   make cli-smoke-cover && go tool covdata percent -i=/tmp/cli-cov
cli-smoke-cover:
	@rm -rf /tmp/cli-cov && mkdir -p /tmp/cli-cov
	FORGED_TEST_RUNTIME=go CLI_COVER_DIR=/tmp/cli-cov "$(ROOT)/scripts/cli-smoke.sh"
	@echo "==> coverage written to /tmp/cli-cov; view with:"
	@echo "    go tool covdata percent -i=/tmp/cli-cov"
	@echo "    go tool covdata textfmt -i=/tmp/cli-cov -o cli-coverage.out"

migration-test:
	cd backend && cargo test --locked --package forged-store migrations::tests

migration-postgres-test:
	cd backend && cargo test --locked --package forged-store migrations::tests::postgres -- --ignored

go-migration-test: go-assets
	cd "$(GO_COMPAT_DIR)" && go test -race -timeout 5m -run 'TestMigration' ./internal/store/...

lint:
	cd backend && cargo fmt --all --check
	cd backend && cargo check --locked --workspace --all-targets --features forged-litestream-fixtures/fixtures

go-lint: go-assets
	@which golangci-lint >/dev/null || (echo "install: brew install golangci-lint, or see https://golangci-lint.run/welcome/install/"; exit 1)
	cd "$(GO_COMPAT_DIR)" && golangci-lint run --timeout 5m $(LINT_ARGS)

vuln:
	cd backend && cargo audit

go-vuln: go-assets
	@which govulncheck >/dev/null || go install golang.org/x/vuln/cmd/govulncheck@latest
	cd "$(GO_COMPAT_DIR)" && govulncheck ./...

ci-local: lint vuln test integration-test scenarios cli-smoke
	@echo "✓ all local Rust CI checks passed"

go-ci-local: go-lint go-vuln go-migration-test go-test go-integration-test go-scenarios cli-smoke-cover
	@echo "==> cmd/forged subprocess coverage:"
	@go tool covdata percent -i=/tmp/cli-cov 2>/dev/null | grep -E '(forged|total)' || true
	@echo "✓ all local Go compatibility checks passed"

# Build the user-facing forge CLI (separate binary from forged server).
forge:
	$(RUST_BUILD) --package forge
	install -m 0755 "$(RUST_BIN_DIR)/forge" "$(ROOT)/forge"

runner:
	$(RUST_BUILD) --package forged-runner
	install -m 0755 "$(RUST_BIN_DIR)/forged-runner" "$(ROOT)/forged-runner"


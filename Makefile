.PHONY: all web web-dist backend build run run-api dev test clean docker docker-run release self-test forge runner agent \
        integration-test scenarios cli-smoke migration-test migration-postgres-test lint vuln ci-local rust-build rust-ci-cache package-web

ROOT := $(CURDIR)
# Version pulled from `git describe`. Falls back to `dev` if not in a git tree.
VERSION ?= $(shell git -C $(ROOT) describe --tags --always --dirty 2>/dev/null || echo dev)
RUST_TARGET_DIR := $(if $(CARGO_TARGET_DIR),$(CARGO_TARGET_DIR),$(ROOT)/backend/target)
RUST_BIN_DIR := $(RUST_TARGET_DIR)/$(if $(CARGO_BUILD_TARGET),$(CARGO_BUILD_TARGET)/)release
RUST_BUILD = FORGED_VERSION="$(VERSION)" CARGO_TARGET_DIR="$(RUST_TARGET_DIR)" cargo build --locked --release --manifest-path backend/Cargo.toml
RUNNER_UID ?= $(shell id -u)
RUNNER_GID ?= $(shell id -g)

all: build

build: backend web-dist

backend: rust-build
	install -m 0755 "$(RUST_BIN_DIR)/forged" "$(ROOT)/forged"

rust-build:
	$(RUST_BUILD) --workspace

rust-ci-cache:
	@test "$(RUNNER_UID)" -gt 0 && test "$(RUNNER_GID)" -gt 0 || { echo 'Set RUNNER_UID and RUNNER_GID to the non-root Runner account' >&2; exit 1; }
	docker build --target rust-ci-seed -t forged-rust-build-cache:locked .
	docker build --target rust-ci --build-arg RUST_REGISTRY_BASE=forged-rust-build-cache:locked \
	  --build-arg RUNNER_UID="$(RUNNER_UID)" --build-arg RUNNER_GID="$(RUNNER_GID)" \
	  -t forged-ci-rust:1.94.1-$(shell shasum -a 256 backend/Cargo.lock | cut -c1-12) .

web-dist:
	cd web && pnpm install --frozen-lockfile --silent && pnpm build

web: web-dist

test:
	cd backend && cargo test --locked --workspace

# Smoke test: start the built application with a fresh SQLite database.
self-test: build
	FORGED_WEB_DIR="$(ROOT)/web/dist" $(ROOT)/forged self-test

# Run k6 load test against a local instance. Requires k6 + FORGED_PAT env.
#   make benchmark BASE_URL=http://localhost:8080 FORGED_PAT=fpat_xxx
benchmark:
	@which k6 >/dev/null || (echo "install k6: brew install k6 / apt install k6"; exit 1)
	k6 run --vus 25 --duration 30s "$(ROOT)/backend/tests/performance/api.js"

# Concurrent git-push stress test. Set REPO_URL.
#   make stress-git REPO_URL='http://admin:fpat_xxx@localhost:8080/admin/loadtest.git'
stress-git:
	"$(ROOT)/backend/tests/performance/git_push.sh" "$(REPO_URL)" 10 5

# Build the Rust release binaries for the current host.
# Output: dist/<component>-rust-<VERSION>-<os>-<arch> + SHA256SUMS-rust.
release: web-dist
	VERSION="$(VERSION)" "$(ROOT)/.github/release/build-assets.sh"
	$(MAKE) package-web VERSION="$(VERSION)"

package-web:
	mkdir -p dist
	test -s web/dist/index.html && test -s web/dist/api-docs/init.js
	COPYFILE_DISABLE=1 tar -czf "dist/forged-web-$(VERSION).tar.gz" -C web/dist .
	cd dist && shasum -a 256 "forged-web-$(VERSION).tar.gz" > SHA256SUMS-web

# Start a local instance under ./_data. First run opens the setup wizard.
run: build
	FORGED_WEB_DIR="$(ROOT)/web/dist" FORGED_HTTP_ADDR="$${FORGED_HTTP_ADDR:-127.0.0.1:8080}" \
	  FORGED_SSH_ADDR="$${FORGED_SSH_ADDR:-127.0.0.1:2222}" \
	  "$(ROOT)/forged" serve --data-dir=_data --migrate

run-api:
	cd backend && FORGED_WEB_DIR= cargo run --locked --bin forged -- serve --migrate --data-dir="$(ROOT)/_data" --http=127.0.0.1:8080 --ssh=127.0.0.1:2222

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
	rm -rf web/dist web/node_modules
	rm -f web/tsconfig.tsbuildinfo forged forge forged-runner forged-agent

# Run the end-to-end integration test: starts a fresh binary on random ports,
# walks auth → repo create → git push → PR create → PR comment → clean shutdown.
# See backend/tests/acceptance/test-install-and-upgrade.sh for the assertions.
integration-test: backend
	BINARY="$(ROOT)/forged" "$(ROOT)/backend/tests/acceptance/test-install-and-upgrade.sh"

# Exercise repository and CI journeys against the Rust application.
scenarios: backend
	BINARY="$(ROOT)/forged" "$(ROOT)/backend/tests/acceptance/test-repository-workflows.sh"

# Exercise the Rust operator CLI against a disposable SQLite installation.
cli-smoke:
	cd backend && cargo test --locked --package forged --test operator_cli

migration-test:
	cd backend && cargo test --locked --package forged-store migrations::tests

migration-postgres-test:
	cd backend && cargo test --locked --package forged-store migrations::tests::postgres -- --ignored

lint:
	cd backend && cargo fmt --all --check
	cd backend && cargo clippy --locked --workspace --all-targets -- -D warnings

vuln:
	cd backend && cargo audit

ci-local: lint vuln test integration-test scenarios
	@echo "✓ all local Rust CI checks passed"

# Build the user-facing forge CLI (separate binary from forged server).
forge:
	$(RUST_BUILD) --package forge
	install -m 0755 "$(RUST_BIN_DIR)/forge" "$(ROOT)/forge"

runner:
	$(RUST_BUILD) --package forged-runner
	install -m 0755 "$(RUST_BIN_DIR)/forged-runner" "$(ROOT)/forged-runner"

agent:
	$(RUST_BUILD) --package forged-agent
	install -m 0755 "$(RUST_BIN_DIR)/forged-agent" "$(ROOT)/forged-agent"

.PHONY: runner-cocoon runner-cocoon-macos
runner-cocoon: runner
	$(MAKE) -C deps/cocoon all

runner-cocoon-macos: runner
	$(MAKE) -C deps/cocoon macos

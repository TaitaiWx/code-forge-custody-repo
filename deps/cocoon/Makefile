SHELL := /bin/bash
.SHELLFLAGS := -eu -o pipefail -c
.ONESHELL:

CACHE := $(CURDIR)/.cache
OUT := $(CACHE)/bin
PREFIX ?= /usr/local
BIN := $(DESTDIR)$(PREFIX)/bin
GUEST := $(DESTDIR)$(PREFIX)/lib/forge/guest

.PHONY: all host macos agents install install-macos
all: host agents

define source
mkdir -p "$(OUT)"
repo="$(CACHE)/$(1).git"
git init --bare -q "$$repo"
git --git-dir="$$repo" fetch -q --no-tags --depth=1 https://github.com/cocoonstack/$(1).git HEAD
rev=$$(git --git-dir="$$repo" rev-parse --verify 'FETCH_HEAD^{commit}')
echo "cocoonstack/$(1) $$rev"
work=$$(mktemp -d "$(CACHE)/$(1).XXXXXXXX")
trap 'rm -rf -- "$$work"' EXIT
git --git-dir="$$repo" archive "$$rev" | tar -xf - -C "$$work"
cd "$$work"
export CGO_ENABLED=0 GOWORK=off
endef

host:
	@test "$$(uname -s)" = Linux
	$(call source,cocoon)
	go build -mod=readonly -trimpath -o "$(OUT)/cocoon" .
	install -m 0755 doctor/check.sh "$(OUT)/cocoon-check"
	echo "$$rev" > "$(OUT)/cocoon.rev"

agents:
	@test "$$(uname -s)" = Linux
	$(call source,cocoon-agent)
	GOOS=linux go build -mod=readonly -trimpath -o "$(OUT)/cocoon-agent" .
	GOOS=windows GOARCH=amd64 go build -mod=readonly -trimpath -o "$(OUT)/cocoon-agent.exe" .
	echo "$$rev" > "$(OUT)/cocoon-agent.rev"

macos:
	@test "$$(uname -sm)" = "Linux x86_64"
	$(call source,cocoon-macos)
	go build -mod=readonly -trimpath -o "$(OUT)/cocoon-macos" .
	echo "$$rev" > "$(OUT)/cocoon-macos.rev"

install:
	install -d "$(BIN)" "$(GUEST)"
	install -m 0755 "$(OUT)/cocoon" "$(OUT)/cocoon-check" "$(BIN)"
	install -m 0755 "$(OUT)/cocoon-agent" "$(OUT)/cocoon-agent.exe" "$(GUEST)"

install-macos:
	install -d "$(BIN)"
	install -m 0755 "$(OUT)/cocoon-macos" "$(BIN)"

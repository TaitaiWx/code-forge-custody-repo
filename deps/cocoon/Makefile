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

.PHONY: linux-snapshot
linux-snapshot:
	@test "$$(uname -sm)" = "Linux x86_64" && test -f "$(ROOTFS)"
	test -n "$$COCOON_ROOT_DIR" && test -n "$(SNAPSHOT)"
	cd "$$COCOON_ROOT_DIR"
	case "$(PROFILE)" in
		web) kind=web cpu=2 memory=3G disk=15G uid=1000 gid=1000 extra=CI=true tools='node -v;pnpm -v' ;;
		osv) kind=osv cpu=2 memory=3G disk=15G uid=1000 gid=1000 extra='PYTHONIOENCODING=utf8 SEMGREP_SEND_METRICS=off SEMGREP_ENABLE_VERSION_CHECK=0 OSV_SCANNER_LOCAL_DB_CACHE_DIRECTORY=/opt/forge/osv GOMEMLIMIT=768MiB GOMAXPROCS=2' tools='ls /opt/forge;command -v semgrep; command -v osv-scanner' ;;
		rust) kind=rust cpu=3 memory=6G disk=35G uid=1001 gid=1002 extra='CARGO_HOME=/usr/local/cargo RUSTUP_HOME=/usr/local/rustup CARGO_NET_OFFLINE=true' tools='cargo -V;rustc -V;ls /opt/forge-target' ;;
		*) echo 'PROFILE must be rust, web or osv' >&2; exit 2 ;;
	esac
	name=prepare-$$kind-$$$$
	cocoon vm run --name "$$name" --cpu "$$cpu" --memory "$$memory" --storage "$$disk" --no-balloon --nics 0 forge-debian:13
	trap 'cocoon vm rm --force "$$name"' EXIT
	guest(){ cocoon vm exec "$$name" -- "$$@"; }
	for i in {1..25};do guest true 2>/dev/null && break;sleep 1;done
	guest mkdir /srv/ci
	tar -h -C / -cf - usr/bin/socat | cocoon vm exec -i "$$name" -- tar -C / -xf -
	cocoon vm exec -i "$$name" -- tar -xzf - -C /srv/ci <"$(abspath $(ROOTFS))"
	cocoon vm exec -i "$$name" -- sh -eu -s <<EOF
	chmod 1777 /srv/ci/tmp
	case "$$kind" in
		rust) chown -R $$uid:$$gid /srv/ci/opt/forge-target ;;
		web) chown -R $$uid:$$gid /srv/ci/opt/forge-pnpm ;;
	esac
	cat > /etc/systemd/system/forge-api.service <<END
	[Service]
	DynamicUser=yes
	ExecStart=/usr/bin/socat TCP-LISTEN:18080,bind=127.0.0.1,reuseaddr,fork,max-children=12 VSOCK-CONNECT:2:18080
	Restart=always
	[Install]
	WantedBy=multi-user.target
	END
	mount --rbind /dev /srv/ci/dev
	mount -t proc -o nosuid,nodev,noexec proc /srv/ci/proc
	mount -t sysfs -o ro,nosuid,nodev,noexec sysfs /srv/ci/sys
	cat > /usr/local/bin/forge-exec <<'END'
	#!/bin/sh
	exec /usr/bin/setpriv --no-new-privs /usr/sbin/chroot --userspec=$$uid:$$gid /srv/ci /usr/bin/env -i PATH=/usr/local/cargo/bin:/usr/local/bin:/usr/local/sbin:/usr/bin:/usr/sbin:/bin:/sbin HOME=/tmp $$extra "\$$@"
	END
	chmod 0755 /usr/local/bin/forge-exec
	systemctl daemon-reload
	systemctl enable --now forge-api
	systemctl is-active forge-api
	sync
	echo 3 >/proc/sys/vm/drop_caches
	systemctl disable --now ssh
	EOF
	guest /usr/local/bin/forge-exec sh -ec "id;test \$$(id -u) = $$uid;test -w /tmp; git --version;command -v curl; $$tools"
	cocoon snapshot save --name "$(SNAPSHOT)" "$$name"

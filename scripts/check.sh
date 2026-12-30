#!/usr/bin/env bash
set -euo pipefail

# Standard validation entry (requires NO eBPF toolchain).
# Validates default workspace members, pilotd-ebpf-common layout tests, ts-rs DTO drift,
# web typecheck/build into isolated build/web, deploy templates, and worktree hygiene.

# shellcheck source=lib/env.sh
source "$(dirname "$0")/lib/env.sh"
pilotd_require_protoc

cd "$PILOTD_REPO_ROOT"

echo "[check] 1/7 workspace metadata (--locked)"
cargo metadata --locked --format-version 1 > /dev/null

echo "[check] 2/7 rustfmt"
cargo fmt --all -- --check

echo "[check] 3/7 clippy (default members, -D warnings)"
cargo clippy --locked --all-targets -- -D warnings

echo "[check] 4/7 clippy (pilotd-ebpf-common, -D warnings)"
cargo clippy --locked -p pilotd-ebpf-common --all-targets -- -D warnings

echo "[check] 5/7 ts-rs DTO drift, web frontend & docs build"
"$PILOTD_REPO_ROOT/scripts/check-web-types.sh"
export PILOTD_WEB_DIST="$PILOTD_BUILD_DIR/web"
"$PILOTD_REPO_ROOT/scripts/build-web.sh"
"$PILOTD_REPO_ROOT/scripts/build-docs.sh"

echo "[check] 6/7 unit & integration tests (default members + pilotd-ebpf-common)"
cargo test --locked
cargo test --locked -p pilotd-ebpf-common
cargo build --locked --bins

echo "[check] 7/7 deploy templates & worktree hygiene"
for service in pilotd-hub pilotd-agent; do
  "$CARGO_TARGET_DIR/debug/$service" --version-json |
    jq -e --arg service "$service" --arg sha "$PILOTD_GIT_SHA" \
      --arg dirty "$PILOTD_GIT_DIRTY" --arg time "$PILOTD_BUILD_TIME" \
      '.service == $service and .git_sha == $sha and .dirty == ($dirty == "true") and .build_time == $time' >/dev/null
done

test -f deploy/sysusers.d/pilotd.conf
test -f deploy/tmpfiles.d/pilotd.conf
test -f deploy/systemd/pilotd-hub.service
test -f deploy/systemd/pilotd-agent.service
test -f deploy/config/shell.kdl
grep -q '^SocketMode=0660$' deploy/systemd/pilotd-shell.socket
grep -q '^SocketGroup=pilotd-agent$' deploy/systemd/pilotd-shell.socket
grep -q '^User=pilotd-shell-disabled$' deploy/systemd/pilotd-shell.service
grep -q '^NoNewPrivileges=yes$' deploy/systemd/pilotd-shell.service
test -f deploy/config/hub.toml.example
grep -Fxq 'SocketMode=0660' deploy/systemd/pilotd-packages.socket
grep -Fxq 'SocketGroup=pilotd-agent' deploy/systemd/pilotd-packages.socket
grep -Fxq 'Wants=pilotd-packages.socket' deploy/systemd/pilotd-agent-packages.conf
grep -Fq 'pilotd-packages/arch' packaging/archlinux/PKGBUILD
test -f deploy/config/agent.toml.example

grep -q '^g pilotd-ipc ' deploy/sysusers.d/pilotd.conf
grep -q '^u pilotd-hub ' deploy/sysusers.d/pilotd.conf
grep -q '^u pilotd-agent ' deploy/sysusers.d/pilotd.conf
grep -q '^d /var/lib/pilotd/hub 0750 pilotd-hub pilotd-hub ' deploy/tmpfiles.d/pilotd.conf
grep -q '^d /var/lib/pilotd/agent 0750 pilotd-agent pilotd-agent ' deploy/tmpfiles.d/pilotd.conf
grep -q '^d /run/pilotd 2750 pilotd-hub pilotd-ipc ' deploy/tmpfiles.d/pilotd.conf
grep -q "^SupplementaryGroups=pilotd-ipc systemd-journal$" deploy/systemd/pilotd-agent.service
test -f deploy/dbus-1/pilotd-agent.conf
node --check < deploy/polkit/60-pilotd-agent.rules
node --check < deploy/polkit/50-pilotd-agent.rules.example
test -f deploy/systemd/pilotd-agent-router.conf.example
test -f deploy/systemd/pilotd-agent-router-ebpf.conf.example
caps='CAP_NET_ADMIN CAP_NET_RAW CAP_BPF CAP_PERFMON CAP_SYS_PTRACE CAP_DAC_READ_SEARCH'
for key in CapabilityBoundingSet AmbientCapabilities; do
  grep -Fxq "$key=$caps" deploy/systemd/pilotd-agent-monitoring.conf
done
grep -Fxq 'nf_conntrack_netlink' deploy/modules-load.d/pilotd-agent.conf
grep -Fq -- '--features pilotd-agent/ebpf' packaging/archlinux/PKGBUILD
grep -Fq 'pilotd-agent.service.d/10-monitoring.conf' packaging/archlinux/PKGBUILD

grep -q '^User=pilotd-agent$' deploy/systemd/pilotd-agent.service
grep -q '^CapabilityBoundingSet=$' deploy/systemd/pilotd-agent.service
grep -q '^AmbientCapabilities=$' deploy/systemd/pilotd-agent.service
grep -q '^NoNewPrivileges=yes$' deploy/systemd/pilotd-agent.service
grep -q '^User=pilotd-hub$' deploy/systemd/pilotd-hub.service
grep -q '^CapabilityBoundingSet=$' deploy/systemd/pilotd-hub.service
grep -q '^AmbientCapabilities=$' deploy/systemd/pilotd-hub.service

if command -v systemd-analyze >/dev/null 2>&1; then
  # systemd-analyze verify may warn on host-missing users/binaries; check syntax parsing explicitly.
  for unit in deploy/systemd/pilotd-hub.service deploy/systemd/pilotd-agent.service deploy/systemd/pilotd-shell.{service,socket} deploy/systemd/pilotd-packages.{service,socket}; do
    out="$(systemd-analyze verify "$unit" 2>&1 || true)"
    if echo "$out" | grep -qiE 'Failed to parse|Unknown lvalue|Assignment outside of section|Invalid syntax'; then
      echo "error: systemd syntax issue in $unit:" >&2
      echo "$out" >&2
      exit 1
    fi
  done
fi

"$CARGO_TARGET_DIR/debug/pilotd-hub" --check-config --syntax-only --config deploy/config/hub.toml.example
"$CARGO_TARGET_DIR/debug/pilotd-agent" --check-config --syntax-only --config deploy/config/agent.toml.example

for pkg_file in \
  packaging/archlinux/PKGBUILD \
  packaging/archlinux/pilotd-hub.install \
  packaging/archlinux/pilotd-agent.install \
  packaging/archlinux/pilotd-hub.sysusers \
  packaging/archlinux/pilotd-agent.sysusers \
  packaging/archlinux/pilotd-hub.tmpfiles \
  packaging/archlinux/pilotd-agent.tmpfiles \
  packaging/archlinux/README.md \
  scripts/build-pacman.sh \
  scripts/deploy-dev-agents.sh; do
  test -f "$pkg_file"
done

for script in scripts/*.sh scripts/lib/*.sh tests/{e2e,packaging}/*.sh \
              packaging/archlinux/PKGBUILD packaging/archlinux/*.install; do
  bash -n "$script"
done
./scripts/build-docs.sh --help >/dev/null
./scripts/build-pacman.sh --help >/dev/null
./scripts/release-pacman.sh --help >/dev/null
./tests/packaging/release-pacman.sh
./tests/packaging/install.sh
./scripts/deploy-dev-agents.sh --help >/dev/null

ws_ver="$(sed -n '/^\[workspace\.package\]/,/^\[/{s/^version[[:space:]]*=[[:space:]]*"\([^"]*\)"/\1/p}' Cargo.toml | head -n 1)"
pkg_ver="$(sed -n 's/^pkgver=//p' packaging/archlinux/PKGBUILD | head -n 1)"
if [[ -z "$ws_ver" || "$ws_ver" != "$pkg_ver" ]]; then
  echo "error: PKGBUILD pkgver ($pkg_ver) != Cargo.toml workspace version ($ws_ver)" >&2
  exit 1
fi

for line in \
  "$(grep '^g pilotd-ipc ' deploy/sysusers.d/pilotd.conf)" \
  "$(grep '^u pilotd-hub ' deploy/sysusers.d/pilotd.conf)" \
  "$(grep '^m pilotd-hub ' deploy/sysusers.d/pilotd.conf)"; do
  grep -Fqx "$line" packaging/archlinux/pilotd-hub.sysusers
done
for line in \
  "$(grep '^g pilotd-ipc ' deploy/sysusers.d/pilotd.conf)" \
  "$(grep '^u pilotd-agent ' deploy/sysusers.d/pilotd.conf)" \
  "$(grep '^m pilotd-agent ' deploy/sysusers.d/pilotd.conf)"; do
  grep -Fqx "$line" packaging/archlinux/pilotd-agent.sysusers
done
for line in \
  "$(grep '^d /var/lib/pilotd/hub ' deploy/tmpfiles.d/pilotd.conf)" \
  "$(grep '^d /run/pilotd ' deploy/tmpfiles.d/pilotd.conf)"; do
  grep -Fqx "$line" packaging/archlinux/pilotd-hub.tmpfiles
done
grep -Fqx "$(grep '^d /var/lib/pilotd/agent ' deploy/tmpfiles.d/pilotd.conf)" packaging/archlinux/pilotd-agent.tmpfiles

if [[ -e "$PILOTD_REPO_ROOT/target" ]]; then
  echo "error: build artifacts leaked into $PILOTD_REPO_ROOT/target" >&2
  exit 1
fi
if [[ -e "$PILOTD_REPO_ROOT/web/dist" ]]; then
  echo "error: web build artifacts leaked into $PILOTD_REPO_ROOT/web/dist" >&2
  exit 1
fi
if [[ -e "$PILOTD_REPO_ROOT/docs/.vitepress/dist" ]]; then
  echo "error: docs build artifacts leaked into $PILOTD_REPO_ROOT/docs/.vitepress/dist" >&2
  exit 1
fi
if [[ -e "$PILOTD_REPO_ROOT/docs/.vitepress/cache" ]]; then
  echo "error: docs cache leaked into $PILOTD_REPO_ROOT/docs/.vitepress/cache" >&2
  exit 1
fi
if find "$PILOTD_REPO_ROOT/crates/pilotd-proto/src" -name '*.rs' ! -name 'lib.rs' ! -name 'validate.rs' \
    ! -name 'dae.rs' ! -name 'dae_history.rs' | grep -q .; then
  echo "error: generated protobuf bindings found in crates/pilotd-proto/src/" >&2
  exit 1
fi

echo "[check] PASS"

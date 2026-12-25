#!/usr/bin/env bash
set -euo pipefail

# Standard validation entry (requires NO eBPF toolchain).
# Validates default workspace members, pilotd-ebpf-common layout tests, deploy templates,
# and verifies no build/generated artifacts leaked into the repository worktree.

# shellcheck source=lib/env.sh
source "$(dirname "$0")/lib/env.sh"
pilotd_require_protoc

cd "$PILOTD_REPO_ROOT"

echo "[check] 1/6 workspace metadata (--locked)"
cargo metadata --locked --format-version 1 > /dev/null

echo "[check] 2/6 rustfmt"
cargo fmt --all -- --check

echo "[check] 3/6 clippy (default members, -D warnings)"
cargo clippy --locked --all-targets -- -D warnings

echo "[check] 4/6 clippy (pilotd-ebpf-common, -D warnings)"
cargo clippy --locked -p pilotd-ebpf-common --all-targets -- -D warnings

echo "[check] 5/6 unit & integration tests (default members + pilotd-ebpf-common)"
cargo test --locked
cargo test --locked -p pilotd-ebpf-common
cargo build --locked --bins

echo "[check] 6/6 deploy templates & worktree hygiene"
test -f deploy/sysusers.d/pilotd.conf
test -f deploy/tmpfiles.d/pilotd.conf
test -f deploy/systemd/pilotd-hub.service
test -f deploy/systemd/pilotd-agent.service
test -f deploy/config/hub.toml.example
test -f deploy/config/agent.toml.example

grep -q '^g pilotd-ipc ' deploy/sysusers.d/pilotd.conf
grep -q '^u pilotd-hub ' deploy/sysusers.d/pilotd.conf
grep -q '^u pilotd-agent ' deploy/sysusers.d/pilotd.conf
grep -q '^d /var/lib/pilotd/hub 0750 pilotd-hub pilotd-hub ' deploy/tmpfiles.d/pilotd.conf
grep -q '^d /var/lib/pilotd/agent 0750 pilotd-agent pilotd-agent ' deploy/tmpfiles.d/pilotd.conf
grep -q '^d /run/pilotd 2750 pilotd-hub pilotd-ipc ' deploy/tmpfiles.d/pilotd.conf
test -f deploy/systemd/pilotd-agent-router.conf.example
test -f deploy/systemd/pilotd-agent-router-ebpf.conf.example

grep -q '^User=pilotd-agent$' deploy/systemd/pilotd-agent.service
grep -q '^CapabilityBoundingSet=$' deploy/systemd/pilotd-agent.service
grep -q '^AmbientCapabilities=$' deploy/systemd/pilotd-agent.service
grep -q '^NoNewPrivileges=yes$' deploy/systemd/pilotd-agent.service
grep -q '^User=pilotd-hub$' deploy/systemd/pilotd-hub.service
grep -q '^CapabilityBoundingSet=$' deploy/systemd/pilotd-hub.service
grep -q '^AmbientCapabilities=$' deploy/systemd/pilotd-hub.service

if command -v systemd-analyze >/dev/null 2>&1; then
  # systemd-analyze verify may warn on host-missing users/binaries; check syntax parsing explicitly.
  for unit in deploy/systemd/pilotd-hub.service deploy/systemd/pilotd-agent.service; do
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

if [[ -e "$PILOTD_REPO_ROOT/target" ]]; then
  echo "error: build artifacts leaked into $PILOTD_REPO_ROOT/target" >&2
  exit 1
fi
if find "$PILOTD_REPO_ROOT/crates/pilotd-proto/src" -name '*.rs' ! -name 'lib.rs' ! -name 'validate.rs' | grep -q .; then
  echo "error: generated protobuf bindings found in crates/pilotd-proto/src/" >&2
  exit 1
fi

echo "[check] PASS"

#!/usr/bin/env bash
set -euo pipefail

# Isolated optional eBPF build entry (requires nightly + rust-src + bpf-linker).
# Never invoked by scripts/build.sh or scripts/check.sh.

# shellcheck source=lib/env.sh
source "$(dirname "$0")/lib/env.sh"

export RUSTUP_HOME="${RUSTUP_HOME:-$PILOTD_CACHE_DIR/rustup}"
EBPF_TOOLCHAIN="${PILOTD_EBPF_TOOLCHAIN:-nightly}"
EBPF_TARGET_DIR="${PILOTD_EBPF_TARGET_DIR:-$PILOTD_BUILD_DIR/ebpf-target}"
mkdir -p "$EBPF_TARGET_DIR"

if ! command -v bpf-linker >/dev/null 2>&1; then
  _nix_bpf_linker="$(ls -1 /nix/store/*-bpf-linker-*/bin/bpf-linker 2>/dev/null | head -n 1 || true)"
  if [[ -n "$_nix_bpf_linker" ]]; then
    export PATH="$(dirname "$_nix_bpf_linker"):$PATH"
  fi
fi
if ! command -v bpf-linker >/dev/null 2>&1; then
  echo "error: bpf-linker not found in PATH; install bpf-linker for optional eBPF builds" >&2
  exit 1
fi
if ! rustup toolchain list | grep -q "^${EBPF_TOOLCHAIN}"; then
  echo "error: rustup toolchain '${EBPF_TOOLCHAIN}' not found in RUSTUP_HOME=$RUSTUP_HOME" >&2
  exit 1
fi

cd "$PILOTD_REPO_ROOT"
CARGO_TARGET_DIR="$EBPF_TARGET_DIR" cargo +"$EBPF_TOOLCHAIN" build \
  --locked \
  --package pilotd-ebpf \
  --target bpfel-unknown-none \
  --profile ebpf-release \
  -Z build-std=core

echo "built eBPF ELF at $EBPF_TARGET_DIR/bpfel-unknown-none/ebpf-release/pilotd-ebpf"

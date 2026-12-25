#!/usr/bin/env bash
# Shared environment setup for pilotd build, check, test, and dev-deployment scripts.
# All build artifacts and temporary files stay under /data/pilotd/dev/.

PILOTD_REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
PILOTD_DEV_ROOT="${PILOTD_DEV_ROOT:-/data/pilotd/dev}"
PILOTD_CACHE_DIR="${PILOTD_CACHE_DIR:-$PILOTD_DEV_ROOT/cache}"
PILOTD_RUNTIME_DIR="${PILOTD_RUNTIME_DIR:-$PILOTD_DEV_ROOT/runtime}"

if [[ -z "${PILOTD_TASK_ID:-}" ]]; then
  _wt_base="$(basename "$PILOTD_REPO_ROOT")"
  if [[ "$PILOTD_REPO_ROOT" == *"/worktrees/"* && -n "$_wt_base" ]]; then
    PILOTD_TASK_ID="$_wt_base"
  else
    PILOTD_TASK_ID="main"
  fi
fi

PILOTD_TASK_TMP="${PILOTD_TASK_TMP:-$PILOTD_DEV_ROOT/tmp/$PILOTD_TASK_ID}"
export CARGO_HOME="${CARGO_HOME:-$PILOTD_CACHE_DIR/cargo}"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$PILOTD_TASK_TMP/build/target}"
export TMPDIR="${TMPDIR:-$PILOTD_TASK_TMP/tmp}"
export PILOTD_BUILD_DIR="${PILOTD_BUILD_DIR:-$PILOTD_TASK_TMP/build}"

mkdir -p "$CARGO_HOME" "$CARGO_TARGET_DIR" "$TMPDIR" "$PILOTD_BUILD_DIR"

if [[ -z "${PROTOC:-}" ]]; then
  if command -v protoc >/dev/null 2>&1; then
    PROTOC="$(command -v protoc)"
  else
    _nix_protoc="$(ls -1 /nix/store/*-protobuf-*/bin/protoc 2>/dev/null | head -n 1 || true)"
    if [[ -n "$_nix_protoc" ]]; then
      PROTOC="$_nix_protoc"
    fi
  fi
fi
if [[ -n "${PROTOC:-}" ]]; then
  export PROTOC
fi

if [[ -z "${PILOTD_GIT_SHA:-}" ]]; then
  PILOTD_GIT_SHA="$(git -C "$PILOTD_REPO_ROOT" rev-parse HEAD 2>/dev/null || echo unknown)"
fi
export PILOTD_GIT_SHA

if [[ -z "${PILOTD_GIT_DIRTY:-}" ]]; then
  if [[ -n "$(git -C "$PILOTD_REPO_ROOT" status --porcelain 2>/dev/null || true)" ]]; then
    PILOTD_GIT_DIRTY="true"
  else
    PILOTD_GIT_DIRTY="false"
  fi
fi
export PILOTD_GIT_DIRTY

if [[ -z "${PILOTD_BUILD_TIME:-}" ]]; then
  PILOTD_BUILD_TIME="$(date -u +%Y-%m-%dT%H:%M:%SZ)"
fi
export PILOTD_BUILD_TIME

pilotd_require_protoc() {
  if [[ -z "${PROTOC:-}" || ! -x "${PROTOC:-}" ]]; then
    echo "error: protoc not found; install protobuf or set PROTOC=/path/to/protoc" >&2
    return 1
  fi
}

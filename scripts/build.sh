#!/usr/bin/env bash
set -euo pipefail

# shellcheck source=lib/env.sh
source "$(dirname "$0")/lib/env.sh"
pilotd_require_protoc

PROFILE="release"
LOCKED="--locked"
OUT_BIN_DIR=""

while [[ $# -gt 0 ]]; do
  case "$1" in
    --release) PROFILE="release" ;;
    --debug) PROFILE="debug" ;;
    --no-locked) LOCKED="" ;;
    --out-bin-dir)
      shift
      OUT_BIN_DIR="${1:?--out-bin-dir requires a path}"
      ;;
    -h|--help)
      echo "usage: $0 [--release|--debug] [--out-bin-dir <dir>] [--no-locked]"
      exit 0
      ;;
    *)
      echo "error: unknown argument: $1" >&2
      exit 2
      ;;
  esac
  shift
done

CARGO_ARGS=(build)
if [[ -n "$LOCKED" ]]; then
  CARGO_ARGS+=("$LOCKED")
fi
if [[ "$PROFILE" == "release" ]]; then
  CARGO_ARGS+=(--release)
fi

cd "$PILOTD_REPO_ROOT"
cargo "${CARGO_ARGS[@]}"

TARGET_BIN_DIR="$CARGO_TARGET_DIR/$PROFILE"
if [[ -n "$OUT_BIN_DIR" ]]; then
  mkdir -p "$OUT_BIN_DIR"
  install -m 0755 "$TARGET_BIN_DIR/pilotd-hub" "$OUT_BIN_DIR/pilotd-hub"
  install -m 0755 "$TARGET_BIN_DIR/pilotd-agent" "$OUT_BIN_DIR/pilotd-agent"
  echo "built binaries installed to $OUT_BIN_DIR"
else
  echo "built binaries at $TARGET_BIN_DIR/pilotd-hub and $TARGET_BIN_DIR/pilotd-agent"
fi

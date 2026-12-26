#!/usr/bin/env bash
set -euo pipefail

# shellcheck source=lib/env.sh
source "$(dirname "$0")/lib/env.sh"
pilotd_require_protoc

PROFILE="release"
LOCKED="--locked"
OUT_BIN_DIR=""
SKIP_WEB=0

while [[ $# -gt 0 ]]; do
  case "$1" in
    --release) PROFILE="release" ;;
    --debug) PROFILE="debug" ;;
    --no-locked) LOCKED="" ;;
    --skip-web) SKIP_WEB=1 ;;
    --out-bin-dir)
      shift
      OUT_BIN_DIR="${1:?--out-bin-dir requires a path}"
      ;;
    -h|--help)
      echo "usage: $0 [--release|--debug] [--out-bin-dir <dir>] [--no-locked] [--skip-web]"
      exit 0
      ;;
    *)
      echo "error: unknown argument: $1" >&2
      exit 2
      ;;
  esac
  shift
done

if [[ "$SKIP_WEB" -eq 0 && -f "$PILOTD_REPO_ROOT/web/package.json" ]]; then
  export PILOTD_WEB_DIST="${PILOTD_WEB_DIST:-$PILOTD_BUILD_DIR/web}"
  "$PILOTD_REPO_ROOT/scripts/build-web.sh"
fi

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
  install -m 0755 "$TARGET_BIN_DIR/pilotd-shell" "$OUT_BIN_DIR/pilotd-shell"
  echo "built binaries installed to $OUT_BIN_DIR"
else
  echo "built binaries at $TARGET_BIN_DIR/pilotd-hub and $TARGET_BIN_DIR/pilotd-agent"
fi

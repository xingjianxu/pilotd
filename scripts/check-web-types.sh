#!/usr/bin/env bash
set -euo pipefail

# Verify ts-rs generated TypeScript DTOs match committed web/src/generated/ with zero drift.

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
# shellcheck source=lib/env.sh
source "$SCRIPT_DIR/lib/env.sh"
pilotd_require_protoc

TARGET_GEN_DIR="${1:-$PILOTD_REPO_ROOT/web/src/generated}"
TMP_GEN="$(mktemp -d "$TMPDIR/ts-rs-check.XXXXXX")"
trap 'rm -rf "$TMP_GEN"' EXIT

cd "$PILOTD_REPO_ROOT"
cargo run --locked -p pilotd-hub --example export_ts -- "$TMP_GEN" >/dev/null

if ! diff -ru "$TARGET_GEN_DIR" "$TMP_GEN"; then
  echo "error: TypeScript DTO drift detected between Rust DTOs and $TARGET_GEN_DIR" >&2
  echo "hint: regenerate via: cargo run --locked -p pilotd-hub --example export_ts -- web/src/generated" >&2
  exit 1
fi

echo "[check-web-types] PASS (zero drift against $TARGET_GEN_DIR)"

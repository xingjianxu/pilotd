#!/usr/bin/env bash
set -euo pipefail

# Cross-component E2E test entry point.
SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
# shellcheck source=lib/env.sh
source "$SCRIPT_DIR/lib/env.sh"

for t in "$PILOTD_REPO_ROOT"/tests/e2e/phase*.sh; do
  if [[ -f "$t" ]]; then
    echo "=== E2E: $(basename "$t") ==="
    bash "$t"
  fi
done
echo "=== E2E: ALL PASSED ==="

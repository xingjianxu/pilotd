#!/usr/bin/env bash
set -euo pipefail
# Opt in on an isolated Arch node with extra/tree installed. The browser
# prepares a removal but never confirms it. No package is changed.
if [[ -z "${PILOTD_PACKAGES_TEST_URL:-}" ]]; then
  echo "SKIP packages browser E2E (requires a disposable Arch node)"
  exit 0
fi
: "${PILOTD_PACKAGES_TEST_NODE:?}" "${PILOTD_PLAYWRIGHT_CORE:?}" "${PILOTD_CHROMIUM:?}"
node "$(dirname "$0")/packages-browser.cjs"

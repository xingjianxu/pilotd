#!/usr/bin/env bash
set -euo pipefail

# Build VitePress documentation site into isolated $PILOTD_BUILD_DIR/docs.

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
# shellcheck source=lib/env.sh
source "$SCRIPT_DIR/lib/env.sh"

OUT_DIR=""
while [[ $# -gt 0 ]]; do
  case "$1" in
    --out-dir)
      shift
      OUT_DIR="${1:?--out-dir requires a path}"
      shift
      ;;
    --help|-h)
      echo "usage: $0 [--out-dir <dir>]"
      exit 0
      ;;
    *)
      echo "error: unknown argument: $1" >&2
      exit 2
      ;;
  esac
done

export PILOTD_DOCS_DIST="${OUT_DIR:-${PILOTD_DOCS_DIST:-$PILOTD_BUILD_DIR/docs}}"
export PILOTD_DOCS_CACHE="${PILOTD_DOCS_CACHE:-$PILOTD_TASK_TMP/build/docs-cache}"
mkdir -p "$PILOTD_DOCS_DIST" "$PILOTD_DOCS_CACHE" "$PILOTD_CACHE_DIR/pnpm"

cd "$PILOTD_REPO_ROOT/docs"

if [[ ! -d node_modules || pnpm-lock.yaml -nt node_modules/.modules.yaml ]]; then
  pnpm install --frozen-lockfile --store-dir "$PILOTD_CACHE_DIR/pnpm"
fi

pnpm run build

for page in \
  index.html \
  ARCHITECTURE.html \
  SECURITY.html \
  guide/shell.html \
  guide/overview.html \
  guide/quick-start.html \
  guide/deployment.html \
  reference/hub-config.html \
  reference/agent-config.html \
  reference/api-and-protocol.html \
  logo.svg \
  favicon.svg; do
  test -f "$PILOTD_DOCS_DIST/$page"
done

cmp "$PILOTD_REPO_ROOT/scripts/install.sh" "$PILOTD_DOCS_DIST/install.sh"
test -d "$PILOTD_DOCS_DIST/assets"
ls "$PILOTD_DOCS_DIST/assets" >/dev/null

echo "[build-docs] built VitePress site at $PILOTD_DOCS_DIST"

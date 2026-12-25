#!/usr/bin/env bash
set -euo pipefail

# Build React + TypeScript + Vite frontend into isolated $PILOTD_BUILD_DIR/web.
# Produces uPlot split chunk and precompressed .br / .gz assets for rust-embed.

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
# shellcheck source=lib/env.sh
source "$SCRIPT_DIR/lib/env.sh"

export PILOTD_WEB_DIST="${PILOTD_WEB_DIST:-$PILOTD_BUILD_DIR/web}"
mkdir -p "$PILOTD_WEB_DIST" "$PILOTD_CACHE_DIR/pnpm"

cd "$PILOTD_REPO_ROOT/web"

if [[ ! -d node_modules || pnpm-lock.yaml -nt node_modules/.modules.yaml ]]; then
  pnpm install --frozen-lockfile --store-dir "$PILOTD_CACHE_DIR/pnpm"
fi

pnpm run typecheck
pnpm run build

test -f "$PILOTD_WEB_DIST/index.html"
test -f "$PILOTD_WEB_DIST/index.html.br"
test -f "$PILOTD_WEB_DIST/index.html.gz"
ls "$PILOTD_WEB_DIST"/assets/uplot-*.js >/dev/null
ls "$PILOTD_WEB_DIST"/assets/uplot-*.js.br >/dev/null
ls "$PILOTD_WEB_DIST"/assets/uplot-*.js.gz >/dev/null

echo "[build-web] built embedded web bundle at $PILOTD_WEB_DIST"

#!/usr/bin/env bash
set -euo pipefail

# Read only literal fields. Never execute a PR's PKGBUILD.
package_version() {
  awk -F= '/^pkgver=/{v=$2} /^pkgrel=/{r=$2} END{print v "-" r}'
}

if [[ ${1:-} == --base ]]; then
  recipe=packaging/archlinux/PKGBUILD
  previous="$(git show "${2:?missing base commit}:$recipe" | package_version)"
  next="$(package_version <"$recipe")"
else
  previous="${1:?missing previous version}"
  next="${2:?missing new version}"
fi

# Numeric major.minor.patch and integer pkgrel, as used by the official packages.
format='^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)-[1-9][0-9]*$'
if [[ ! "$previous" =~ $format || ! "$next" =~ $format || "$previous" == "$next" ]] ||
   ! printf '%s\n' "$previous" "$next" | LC_ALL=C sort -V -C; then
  echo "error: increase PKGBUILD pkgrel or pkgver ($previous -> $next)" >&2
  exit 1
fi
echo "[arch] package version $previous -> $next"

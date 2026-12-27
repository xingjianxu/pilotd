#!/usr/bin/env bash
set -euo pipefail

# shellcheck source=lib/env.sh
source "$(dirname "$0")/lib/env.sh"

repo=xingjianxu/pilotd
package_dir="${PILOTD_PKG_OUT_DIR:-$PILOTD_DEV_ROOT/packages/archlinux}"
tag=""
dry_run=0
latest=0
while (( $# )); do
  case "$1" in
    --package-dir) shift; package_dir="${1:?--package-dir requires a directory}" ;;
    --tag) shift; tag="${1:?--tag requires a tag}" ;;
    --latest) latest=1 ;;
    --dry-run) dry_run=1 ;;
    -h|--help)
      cat <<'EOF'
usage: scripts/release-pacman.sh [--package-dir DIR] [--tag TAG | --latest] [--dry-run]

Publish the existing Arch packages to a new GitHub Release in xingjianxu/pilotd.
  --package-dir DIR  build-pacman.sh output (default: $PILOTD_PKG_OUT_DIR or
                     /data/pilotd/dev/packages/archlinux)
  --tag TAG          New tag (default: v<pkgver>-<pkgrel>)
  --latest           Publish the default branch tip and verify GitHub Latest
  --dry-run          Verify and list assets locally without contacting GitHub
EOF
      exit 0 ;;
    *) echo "error: unknown argument: $1" >&2; exit 2 ;;
  esac
  shift
done

fail() {
  echo "error: $*" >&2
  exit 1
}

if (( latest )) && [[ -n "$tag" ]]; then
  fail "--latest requires the canonical package tag"
fi

# Work on private copies so a concurrent build cannot change files after validation.
stage="$(mktemp -d "$(realpath "$TMPDIR")/release-pacman.XXXXXXXX")"
trap 'rm -rf -- "$stage"' EXIT
copy_asset() {
  local file="$package_dir/$1"
  [[ -f "$file" && ! -L "$file" ]] || fail "missing or invalid asset: $file"
  cp -- "$file" "$stage/"
}

copy_asset manifest.json
copy_asset SHA256SUMS
manifest="$stage/manifest.json"
metadata="$(jq -ser '
  select(length == 1) | .[0] |
  "-\(.pkgver)-\(.pkgrel)-\(.arch).pkg.tar." as $suffix |
  select(
    .dirty == false and (.git_sha | test("\\A[0-9a-f]{40}\\z")) and
    (.pkgver | test("\\A[A-Za-z0-9._]+\\z")) and
    (.pkgrel | test("\\A[0-9]+([.][0-9]+)?\\z")) and
    (.arch | test("\\A[A-Za-z0-9_]+\\z")) and
    (.packages | type == "array" and (map(.name) | sort == ["pilotd-agent", "pilotd-hub"])) and
    all(.packages[];
      (.name + $suffix) as $prefix |
      (.filename | startswith($prefix) and (ltrimstr($prefix) | test("\\A[a-zA-Z0-9]+\\z"))) and
      (.sha256 | test("\\A[0-9a-f]{64}\\z"))
    )
  ) | [.git_sha, (.pkgver + "-" + .pkgrel), .packages[].filename] | @tsv
' "$manifest")" || fail "invalid package manifest in $package_dir"
IFS=$'\t' read -r sha version package1 package2 <<<"$metadata"
tag="${tag:-v$version}"
[[ "$tag" =~ ^[A-Za-z0-9][A-Za-z0-9._-]*$ ]] && git check-ref-format "refs/tags/$tag" ||
  fail "invalid tag: $tag"

copy_asset "$package1"
copy_asset "$package2"
cd "$stage"
jq -r '.packages[] | "\(.sha256)  \(.filename)"' manifest.json | cmp - SHA256SUMS ||
  fail "SHA256SUMS does not match manifest.json"
sha256sum --check --strict SHA256SUMS

assets=("$package1" "$package2" SHA256SUMS manifest.json)
printf 'GitHub Release: %s %s (%s)\n' "$repo" "$tag" "$sha"
printf '  %s\n' "${assets[@]}"
if (( dry_run )); then
  exit 0
fi

github_api() {
  gh api --hostname github.com "repos/$repo/$1" "${@:2}"
}

verify_latest() {
  local actual file
  actual="$(github_api "git/ref/tags/$tag" --jq .object.sha)"
  [[ "$actual" == "$sha" ]] || fail "$tag points to $actual, expected $sha"
  actual="$(github_api releases/latest --jq .tag_name)"
  [[ "$actual" == "$tag" ]] || fail "GitHub Latest is $actual, expected $tag"
  # Exercise the same public download URLs as install.sh, including the manifest.
  for file in "${assets[@]}"; do
    curl -q -fsSL --proto '=https' --retry 3 "https://github.com/$repo/releases/latest/download/$file" |
      cmp - "$file" || fail "latest download differs: $file"
  done
  echo "[release-pacman] verified https://github.com/$repo/releases/tag/$tag ($sha)"
}

flags=()
notes="Arch Linux packages built from $sha."
if (( latest )); then
  head="$(github_api commits/HEAD --jq .sha)"
  [[ "$head" == "$sha" ]] || fail "refusing to publish $sha, default branch now at $head"
  current="$(github_api releases/latest --jq .tag_name)"
  if [[ "$current" == "$tag" ]]; then
    verify_latest
    exit 0
  fi
  "$PILOTD_REPO_ROOT/scripts/check-package-version.sh" "${current#v}" "$version"
  flags+=(--latest)
  notes+=" Hub serves HTTP only. For upgrades from built-in TLS, remove tls_cert and tls_key, restrict direct access and migrate Agents before restarting. https://xingjianxu.github.io/pilotd/guide/certificates.html#upgrade"
fi

# --target only applies to new tags. Do not silently reuse a tag on another commit.
refs="$(github_api "git/matching-refs/tags/$tag")"
jq -e --arg ref "refs/tags/$tag" 'all(.[]; .ref != $ref)' <<<"$refs" >/dev/null ||
  fail "tag $tag already exists; check the release and package version"
gh release create "$tag" "${assets[@]}" --repo "github.com/$repo" --target "$sha" \
  --title "pilotd $version (Arch Linux)" --notes "$notes" "${flags[@]}"
if (( latest )); then
  verify_latest
fi

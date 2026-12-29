#!/usr/bin/env bash
set -euo pipefail

source "$(dirname "$0")/../../scripts/lib/env.sh"
release="$PILOTD_REPO_ROOT/scripts/release-pacman.sh"
work="$(mktemp -d "$(realpath "$TMPDIR")/test-release-pacman.XXXXXXXX")"
trap 'rm -rf -- "$work"' EXIT
export PATH="$work:$PATH" PILOTD_PKG_OUT_DIR="$work/package dir" GH_LOG="$work/calls"
mkdir "$PILOTD_PKG_OUT_DIR"
cd "$PILOTD_PKG_OUT_DIR"

# Never contact GitHub. Record both the tag lookup and the exact upload arguments.
cat >"$work/gh" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
echo "$*" >>"$GH_LOG"
case "$1" in
  api)
    if [[ "${FAIL_API:-}" == 1 ]]; then exit 1; fi
    case "$4" in
      */commits/HEAD) echo "${HEAD_SHA:-$sha}" ;;
      */releases/latest)
        if [[ -e "$GH_LOG.published" ]]; then
          echo "${AFTER:-v1.2.3-4}"
        else
          echo "${LATEST:-v1.2.3-3}"
        fi ;;
      */git/ref/tags/*) echo "${TAG_SHA:-$sha}" ;;
      *) echo "${REFS:-[]}" ;;
    esac ;;
  release)
    test "$PWD" != "$PILOTD_PKG_OUT_DIR"
    sha256sum -c SHA256SUMS
    test -f manifest.json
    if [[ "${!#}" == --latest && "${RELEASE_STATUS:-0}" == 0 ]]; then
      touch "$GH_LOG.published"
    fi
    exit "${RELEASE_STATUS:-0}" ;;
  *) exit 2 ;;
esac
EOF
cat >"$work/curl" <<'EOF'
#!/usr/bin/env bash
set -eu
url="${!#}"
file="${url##*/}"
[[ "$url" == "https://github.com/xingjianxu/pilotd/releases/latest/download/$file" ]]
echo "$file" >>"$GH_LOG.downloads"
cat "$PILOTD_PKG_OUT_DIR/$file"
if [[ "$file" == "${CORRUPT:-}" ]]; then echo damage; fi
EOF
chmod +x "$work/gh" "$work/curl"
[[ "$(command -v curl)" == "$work/curl" ]]
[[ "$(command -v gh)" == "$work/gh" && -x "$work/gh" ]] || exit 1
export sha=1234567890abcdef1234567890abcdef12345678
hub=pilotd-hub-1.2.3-4-x86_64.pkg.tar.zst
agent=pilotd-agent-1.2.3-4-x86_64.pkg.tar.zst
echo hub >"$hub"
echo agent >"$agent"
touch pilotd-hub-old.pkg.tar.zst
sha256sum "$hub" "$agent" >SHA256SUMS
cat >manifest.json <<EOF
{"git_sha":"$sha","dirty":false,"pkgver":"1.2.3","pkgrel":"4","arch":"x86_64",
 "packages":[
   {"name":"pilotd-hub","filename":"$hub","sha256":"$(awk 'NR==1 {print $1}' SHA256SUMS)"},
   {"name":"pilotd-agent","filename":"$agent","sha256":"$(awk 'NR==2 {print $1}' SHA256SUMS)"}
 ]}
EOF

expect_failure() {
  : >"$GH_LOG"
  if "$release" "$@" >"$work/output" 2>&1; then
    echo "unexpected release success" >&2
    exit 1
  fi
}

"$release" --dry-run >"$work/output"
grep -Fq "v1.2.3-4 ($sha)" "$work/output"
test ! -e "$GH_LOG"
REFS='[{"ref":"refs/tags/test-2"}]' "$release" --package-dir "$PWD" --tag test > /dev/null
diff -u - "$GH_LOG" <<EOF
api --hostname github.com repos/xingjianxu/pilotd/git/matching-refs/tags/test
release create test $hub $agent SHA256SUMS manifest.json --repo github.com/xingjianxu/pilotd --target $sha --title pilotd 1.2.3-4 (Arch Linux) --notes Arch Linux packages built from $sha.
EOF

REFS='[{"ref":"refs/tags/v1.2.3-4"}]' expect_failure
test "$(wc -l <"$GH_LOG")" -eq 1
FAIL_API=1 expect_failure
test "$(wc -l <"$GH_LOG")" -eq 1
RELEASE_STATUS=1 expect_failure
grep -q '^release create v1.2.3-4 ' "$GH_LOG"

version_check="$PILOTD_REPO_ROOT/scripts/check-package-version.sh"
"$version_check" 0.1.0-9 0.1.0-10
"$version_check" 0.1.0-11 0.2.0-1
for v in 0.1.0-9 0.1.0-10 0.0.9-12 invalid; do
  if "$version_check" 0.1.0-10 "$v" 2>/dev/null; then exit 1; fi
done

build="$PILOTD_REPO_ROOT/scripts/build-pacman.sh"
# Use an isolated development root even when simulating configured VMs.
export PILOTD_DEV_ROOT="$work/dev" PILOTD_RUNTIME_DIR="$work/dev/runtime"
mkdir -p "$PILOTD_RUNTIME_DIR/etc" "$PILOTD_DEV_ROOT/packages/archlinux"
touch "$PILOTD_RUNTIME_DIR/etc/agent-vms.ssh-config"
if "$build" --publish >"$work/output" 2>&1; then exit 1; fi
grep -q 'requires the standard checked build' "$work/output"
export PILOTD_PKG_OUT_DIR="$PILOTD_DEV_ROOT/packages/archlinux"
for arg in --source-only --no-check; do
  if "$build" --publish "$arg" >"$work/output" 2>&1; then exit 1; fi
  grep -q 'requires the standard checked build' "$work/output"
done
if HEAD_SHA=old "$build" --publish >"$work/output" 2>&1; then exit 1; fi
grep -q 'requires the GitHub default branch tip' "$work/output"

# A concurrent run must stop before staging or invoking the eBPF toolchain.
(
  flock -n 6
  if "$build" --stage-dir "$work/stage dir" >"$work/output" 2>&1; then exit 1; fi
  grep -q 'another packaging run' "$work/output"
  test ! -e "$work/stage dir"
) 6>"$PILOTD_PKG_OUT_DIR/.build.lock"

export PILOTD_PKG_OUT_DIR="$PWD"
expect_failure --latest --tag custom
test ! -s "$GH_LOG"
HEAD_SHA=old expect_failure --latest
if grep -q '^release create' "$GH_LOG"; then exit 1; fi
LATEST=v1.2.3-5 expect_failure --latest
if grep -q '^release create' "$GH_LOG"; then exit 1; fi
RELEASE_STATUS=1 expect_failure --latest
grep -q '^release create .* --latest$' "$GH_LOG"
: >"$GH_LOG"
"$release" --latest >"$work/output"
grep -q "^release create v1.2.3-4 .* --target $sha .* --latest$" "$GH_LOG"
printf '%s\n' "$hub" "$agent" SHA256SUMS manifest.json | diff -u - "$GH_LOG.downloads"
# A retry verifies the existing assets and never modifies a tag or release.
"$release" --latest >"$work/output"
test "$(grep -c '^release create' "$GH_LOG")" -eq 1
TAG_SHA=wrong expect_failure --latest
CORRUPT=manifest.json expect_failure --latest
CORRUPT="$hub" expect_failure --latest
if grep -q "^release create" "$GH_LOG"; then exit 1; fi
rm "$GH_LOG.published"
AFTER=v1.2.3-3 expect_failure --latest
grep -q 'GitHub Latest is' "$work/output"

cp manifest.json "$work/original"
for change in '.dirty=true' '.git_sha="bad"' '.packages[0].filename="../outside"' \
              '.packages[0].sha256=("0"*64)' '.packages[1]=.packages[0]'; do
  jq "$change" "$work/original" >manifest.json
  expect_failure
  test ! -s "$GH_LOG"
done
cp "$work/original" manifest.json
expect_failure --tag 'bad..tag'
test ! -s "$GH_LOG"
echo changed >>"$hub"
expect_failure
test ! -s "$GH_LOG"
echo hub >"$hub"
echo extra >>SHA256SUMS
expect_failure
test ! -s "$GH_LOG"
sha256sum "$hub" "$agent" >SHA256SUMS
mv "$agent" "$work/real-agent"
ln -s "$work/real-agent" "$agent"
expect_failure
test ! -s "$GH_LOG"
rm "$agent"
expect_failure
test ! -s "$GH_LOG"
echo "[release-pacman] PASS"

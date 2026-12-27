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
    echo "${REFS:-[]}" ;;
  release)
    test "$PWD" != "$PILOTD_PKG_OUT_DIR"
    sha256sum -c SHA256SUMS
    test -f manifest.json
    exit "${RELEASE_STATUS:-0}" ;;
  *) exit 2 ;;
esac
EOF
chmod +x "$work/gh"
[[ "$(command -v gh)" == "$work/gh" && -x "$work/gh" ]] || exit 1
sha=1234567890abcdef1234567890abcdef12345678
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

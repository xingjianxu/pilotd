#!/usr/bin/env bash
set -euo pipefail

if [[ "${PILOTD_TEST_PACMAN_STAGE:-}" != 1 ]]; then
  echo "SKIP Arch staging E2E (set PILOTD_TEST_PACMAN_STAGE=1 with the eBPF toolchain)"
  exit 0
fi

source "$(dirname "$0")/../../scripts/lib/env.sh"
root="$(mktemp -d "$TMPDIR/pacman-stage.XXXXXXXX")"
trap 'rm -rf -- "$root"' EXIT
export PILOTD_BUILD_DIR="$root/build" PILOTD_PKG_OUT_DIR="$root/unused"
stage="$root/stage dir"
mkdir -p "$stage/nested"
echo keep >"$stage/nested/.sentinel"
echo outdated >"$stage/PKGBUILD"

build="$PILOTD_REPO_ROOT/scripts/build-pacman.sh"
"$build" --source-only --stage-dir "$stage" &
first=$!
(cd "$root" && PILOTD_BUILD_DIR=build "$build" --source-only >stage.log) &
second=$!
failed=0
wait "$first" || failed=1
wait "$second" || failed=1
(( failed == 0 ))
grep -qx keep "$stage/nested/.sentinel"
test ! -e "$PILOTD_PKG_OUT_DIR"
grep -Fq " at $PILOTD_BUILD_DIR/pacman/stage." "$root/stage.log"
test -s "$stage/pilotd-ebpf.o"
grep -Fxq "PILOTD_GIT_SHA=$(git -C "$PILOTD_REPO_ROOT" rev-parse HEAD)" "$stage/build.env"
diff -qr -x nested "$stage" "$PILOTD_BUILD_DIR"/pacman/stage.*
echo "Parallel Arch staging and directory reuse PASS"

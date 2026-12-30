#!/usr/bin/env bash
# The entire scenario runs in private user, mount, PID and network namespaces.
set -euo pipefail
if [[ ${PILOTD_TEST_FIREWALL:-} != 1 ]]; then
  echo "SKIP nftables E2E (set PILOTD_TEST_FIREWALL=1 with user namespaces available)"
  exit 0
fi
source "$(dirname "$0")/../../scripts/lib/env.sh"
cd "$PILOTD_REPO_ROOT"
bin="$(realpath "${PILOTD_TEST_BIN_DIR:-$CARGO_TARGET_DIR/debug}")"
test -x "$bin/pilotd-hub"
test -x "$bin/pilotd-agent"
umask 077
root="$(mktemp -d "$TMPDIR/firewall.XXXXXXXX")"
trap 'rm -rf -- "$root"' EXIT

# systemd-journal-remote can be used outside systemd to produce a fixture file.
# Native journal readers see only this private directory inside the test.
journal_remote="${PILOTD_TEST_JOURNAL_REMOTE:-}"
if [[ -z "$journal_remote" ]]; then
  for tool in /usr/lib/systemd/systemd-journal-remote /run/current-system/sw/lib/systemd/systemd-journal-remote; do
    if [[ -x "$tool" ]]; then journal_remote="$tool"; break; fi
  done
fi
export PILOTD_TEST_JOURNAL_REMOTE="$journal_remote"
export TMPDIR="$root/tmp"
export XDG_CACHE_HOME="$root/cache"
export DBUS_SYSTEM_BUS_ADDRESS="unix:path=$root/no-system-bus"
mkdir -p "$TMPDIR" "$XDG_CACHE_HOME"
timeout --kill-after=10s 240s unshare --user --map-current-user --keep-caps \
  --mount --propagation private --pid --fork --kill-child --mount-proc --net \
  -- python3 tests/e2e/firewall.py "$root" "$bin"

#!/usr/bin/env bash
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
# shellcheck source=../../scripts/lib/env.sh
source "$REPO_ROOT/scripts/lib/env.sh"
pilotd_require_protoc

ISO_DIR="$(mktemp -d "$TMPDIR/e2e-issue7.XXXXXX")"
RT_DIR="$ISO_DIR/runtime"
FAKE_BIN_V1="$ISO_DIR/bin-v1"
FAKE_BIN_V2="$ISO_DIR/bin-v2"
mkdir -p "$FAKE_BIN_V1" "$FAKE_BIN_V2"

cleanup() {
  "$REPO_ROOT/scripts/dev-ctl.sh" --runtime-dir "$RT_DIR" stop all >/dev/null 2>&1 || true
  rm -rf "$ISO_DIR"
}
trap cleanup EXIT

echo "[1/4] Build default members cleanly without BPF toolchain"
"$REPO_ROOT/scripts/build.sh" --release --out-bin-dir "$FAKE_BIN_V1"
test -x "$FAKE_BIN_V1/pilotd-hub"
test -x "$FAKE_BIN_V1/pilotd-agent"
test ! -e "$REPO_ROOT/target"

echo "[2/4] Deploy to isolated runtime & verify independent start/stop, version, isolation, permissions"
"$REPO_ROOT/scripts/deploy-dev.sh" \
  --runtime-dir "$RT_DIR" \
  --source-dir "$REPO_ROOT" \
  --hub-listen "127.0.0.1:18743" \
  --prebuilt-bin-dir "$FAKE_BIN_V1"

EXPECTED_SHA="$(git -C "$REPO_ROOT" rev-parse HEAD)"
test "$(stat -c '%a' "$RT_DIR/data/hub")" = "750"
test "$(stat -c '%a' "$RT_DIR/data/agent")" = "750"
test "$(stat -c '%a' "$RT_DIR/run/hub.sock")" = "660"
test "$(stat -c '%a' "$RT_DIR/etc/agent.token")" = "600"

HEALTH_JSON="$("$REPO_ROOT/scripts/dev-ctl.sh" --runtime-dir "$RT_DIR" health)"
echo "$HEALTH_JSON" | head -n 1 | jq -e ".status == \"ok\" and .git_sha == \"$EXPECTED_SHA\"" >/dev/null
STATUS_OUT="$("$REPO_ROOT/scripts/dev-ctl.sh" --runtime-dir "$RT_DIR" status)"
grep -q 'hub: running' <<<"$STATUS_OUT"
grep -q 'agent: running' <<<"$STATUS_OUT"
VERSION_OUT="$("$REPO_ROOT/scripts/dev-ctl.sh" --runtime-dir "$RT_DIR" version)"
grep -q "$EXPECTED_SHA" <<<"$VERSION_OUT"
AGENT_JSON="$(cat "$RT_DIR/run/agent-status.json")"
echo "$AGENT_JSON" | jq -e '.listening_sockets == 0 and .profile == "basic"' >/dev/null

# Independent stop/start check
HUB_PID_BEFORE="$(cat "$RT_DIR/run/hub.pid")"
"$REPO_ROOT/scripts/dev-ctl.sh" --runtime-dir "$RT_DIR" stop agent
kill -0 "$HUB_PID_BEFORE"
"$REPO_ROOT/scripts/dev-ctl.sh" --runtime-dir "$RT_DIR" start agent
test "$(cat "$RT_DIR/run/hub.pid")" = "$HUB_PID_BEFORE"

AGENT_PID_BEFORE="$(cat "$RT_DIR/run/agent.pid")"
"$REPO_ROOT/scripts/dev-ctl.sh" --runtime-dir "$RT_DIR" stop hub
kill -0 "$AGENT_PID_BEFORE"
"$REPO_ROOT/scripts/dev-ctl.sh" --runtime-dir "$RT_DIR" start hub
test "$(cat "$RT_DIR/run/agent.pid")" = "$AGENT_PID_BEFORE"

# Persist marker data & verify config/data/token survive redeploy and rollback
echo "keep-me-hub" >"$RT_DIR/data/hub/sentinel.txt"
echo "keep-me-agent" >"$RT_DIR/data/agent/sentinel.txt"
TOKEN_HASH_BEFORE="$(sha256sum "$RT_DIR/etc/agent.token" | awk '{print $1}')"
HUB_CFG_HASH_BEFORE="$(sha256sum "$RT_DIR/etc/hub.toml" | awk '{print $1}')"

echo "[3/4] Verify serial deploy lock & downgrade rejection"
flock "$RT_DIR/run/deploy.lock" sleep 3 &
LOCK_PID=$!
sleep 0.2
if "$REPO_ROOT/scripts/deploy-dev.sh" \
  --runtime-dir "$RT_DIR" \
  --source-dir "$REPO_ROOT" \
  --prebuilt-bin-dir "$FAKE_BIN_V1" >/dev/null 2>&1; then
  echo "error: expected concurrent deploy to be rejected by flock" >&2
  exit 1
fi
wait "$LOCK_PID"

# Downgrade test: fake current deployed SHA to HEAD, then try deploying an ancestor commit
ANCESTOR_SHA="$(git -C "$REPO_ROOT" rev-parse HEAD~1)"
TMP_REPO="$ISO_DIR/ancestor-repo"
git clone -q --shared "$REPO_ROOT" "$TMP_REPO"
git -C "$TMP_REPO" checkout -q --detach "$ANCESTOR_SHA"
if "$REPO_ROOT/scripts/deploy-dev.sh" \
  --runtime-dir "$RT_DIR" \
  --source-dir "$TMP_REPO" \
  --prebuilt-bin-dir "$FAKE_BIN_V1" >/dev/null 2>&1; then
  echo "error: expected downgrade deploy to be refused" >&2
  exit 1
fi

echo "[4/4] Simulate deploy failure (auto-rollback) & clean re-deploy retaining only current binaries"
touch "$RT_DIR/bin/stale-old-binary"
if "$REPO_ROOT/scripts/deploy-dev.sh" \
  --runtime-dir "$RT_DIR" \
  --source-dir "$REPO_ROOT" \
  --prebuilt-bin-dir "$FAKE_BIN_V1" \
  --inject-fail-after-install >/dev/null 2>&1; then
  echo "error: expected injected failure to exit non-zero" >&2
  exit 1
fi
"$REPO_ROOT/scripts/dev-ctl.sh" --runtime-dir "$RT_DIR" health >/dev/null
test "$(cat "$RT_DIR/data/hub/sentinel.txt")" = "keep-me-hub"
test "$(cat "$RT_DIR/data/agent/sentinel.txt")" = "keep-me-agent"
test "$(sha256sum "$RT_DIR/etc/agent.token" | awk '{print $1}')" = "$TOKEN_HASH_BEFORE"
test "$(sha256sum "$RT_DIR/etc/hub.toml" | awk '{print $1}')" = "$HUB_CFG_HASH_BEFORE"

# Clean re-deploy removes stray old binary and keeps config/data/token intact
"$REPO_ROOT/scripts/deploy-dev.sh" \
  --runtime-dir "$RT_DIR" \
  --source-dir "$REPO_ROOT" \
  --prebuilt-bin-dir "$FAKE_BIN_V1"
BIN_LIST="$(find "$RT_DIR/bin" -maxdepth 1 -type f -printf '%f\n' | sort | tr '\n' ' ')"
test "$BIN_LIST" = "pilotd-agent pilotd-hub "
test "$(cat "$RT_DIR/data/hub/sentinel.txt")" = "keep-me-hub"
test "$(cat "$RT_DIR/data/agent/sentinel.txt")" = "keep-me-agent"
test "$(sha256sum "$RT_DIR/etc/agent.token" | awk '{print $1}')" = "$TOKEN_HASH_BEFORE"

echo "phase1_issue7 E2E PASS"

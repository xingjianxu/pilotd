#!/usr/bin/env bash
set -euo pipefail

# Serial development deployment with downgrade protection, atomic binary swap,
# automatic rollback on failure, and single-current-version binary retention.

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
SOURCE_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"
RUNTIME_DIR="/data/pilotd/dev/runtime"
ALLOW_REPLACE=0
INJECT_FAIL_AFTER_INSTALL=0
HUB_LISTEN="127.0.0.1:18443"
SKIP_BUILD=0
PREBUILT_BIN_DIR=""

while [[ $# -gt 0 ]]; do
  case "$1" in
    --runtime-dir)
      shift
      RUNTIME_DIR="${1:?--runtime-dir requires a path}"
      ;;
    --source-dir)
      shift
      SOURCE_DIR="${1:?--source-dir requires a path}"
      ;;
    --hub-listen)
      shift
      HUB_LISTEN="${1:?--hub-listen requires host:port}"
      ;;
    --prebuilt-bin-dir)
      shift
      PREBUILT_BIN_DIR="${1:?--prebuilt-bin-dir requires a path}"
      SKIP_BUILD=1
      ;;
    --allow-replace)
      ALLOW_REPLACE=1
      ;;
    --inject-fail-after-install)
      INJECT_FAIL_AFTER_INSTALL=1
      ;;
    -h|--help)
      echo "usage: $0 [--runtime-dir <dir>] [--source-dir <repo>] [--hub-listen <host:port>] [--prebuilt-bin-dir <dir>] [--allow-replace] [--inject-fail-after-install]"
      exit 0
      ;;
    *)
      echo "error: unknown argument: $1" >&2
      exit 2
      ;;
  esac
  shift
done

# shellcheck source=lib/env.sh
PILOTD_RUNTIME_DIR="$RUNTIME_DIR" source "$SCRIPT_DIR/lib/env.sh"

BIN_DIR="$RUNTIME_DIR/bin"
ETC_DIR="$RUNTIME_DIR/etc"
DATA_DIR="$RUNTIME_DIR/data"
RUN_DIR="$RUNTIME_DIR/run"
LOG_DIR="$RUNTIME_DIR/logs"
SERVICE_TARGET=all
if [[ -f "$ETC_DIR/agent-vms.ssh-config" ]]; then
  SERVICE_TARGET=hub
fi

mkdir -p "$BIN_DIR" "$ETC_DIR/certs" "$DATA_DIR/hub" "$DATA_DIR/agent" "$RUN_DIR" "$LOG_DIR"
chmod 0750 "$DATA_DIR/hub" "$DATA_DIR/agent" "$RUN_DIR"

exec 9>"$RUN_DIR/deploy.lock"
if ! flock -n 9; then
  echo "error: another deployment holds $RUN_DIR/deploy.lock" >&2
  exit 1
fi

TARGET_SHA="$(git -C "$SOURCE_DIR" rev-parse HEAD)"
TARGET_DIRTY="false"
if [[ -n "$(git -C "$SOURCE_DIR" status --porcelain 2>/dev/null || true)" ]]; then
  TARGET_DIRTY="true"
fi

MANIFEST="$RUN_DIR/deployed-version.json"
if [[ -f "$MANIFEST" && "$ALLOW_REPLACE" -eq 0 ]]; then
  CURRENT_SHA="$(jq -r '.git_sha // ""' "$MANIFEST")"
  if [[ -n "$CURRENT_SHA" && "$CURRENT_SHA" != "$TARGET_SHA" ]]; then
    if ! git -C "$SOURCE_DIR" merge-base --is-ancestor "$CURRENT_SHA" "$TARGET_SHA" 2>/dev/null; then
      echo "error: refusing downgrade or unrelated deploy ($CURRENT_SHA -> $TARGET_SHA); pass --allow-replace to override" >&2
      exit 1
    fi
  fi
fi

bootstrap_etc() {
  local ca_pem="$ETC_DIR/certs/ca.pem"
  local ca_key="$ETC_DIR/certs/ca.key"
  local srv_pem="$ETC_DIR/certs/server.pem"
  local srv_key="$ETC_DIR/certs/server.key"
  local srv_csr="$ETC_DIR/certs/server.csr"
  local ext_cfg="$ETC_DIR/certs/ext.cnf"

  if [[ ! -f "$srv_pem" || ! -f "$srv_key" ]]; then
    openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes \
      -keyout "$ca_key" -out "$ca_pem" -days 365 -subj "/CN=pilotd-dev-ca" >/dev/null 2>&1
    chmod 0600 "$ca_key"
    cat >"$ext_cfg" <<EOF
basicConstraints=CA:FALSE
keyUsage=digitalSignature,keyEncipherment
extendedKeyUsage=serverAuth
subjectAltName=DNS:localhost,IP:127.0.0.1
EOF
    openssl req -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes \
      -keyout "$srv_key" -out "$srv_csr" -subj "/CN=localhost" >/dev/null 2>&1
    openssl x509 -req -in "$srv_csr" -CA "$ca_pem" -CAkey "$ca_key" -CAcreateserial \
      -out "$srv_pem" -days 365 -extfile "$ext_cfg" >/dev/null 2>&1
    chmod 0600 "$srv_key"
    chmod 0644 "$ca_pem" "$srv_pem"
    rm -f "$srv_csr" "$ext_cfg" "$ETC_DIR/certs/ca.srl"
  fi

  if [[ ! -f "$ETC_DIR/agent.token" ]]; then
    openssl rand -base64 32 | tr '+/' '-_' | tr -d '=' >"$ETC_DIR/agent.token"
    chmod 0600 "$ETC_DIR/agent.token"
  fi

  if [[ ! -f "$ETC_DIR/hub.toml" ]]; then
    cat >"$ETC_DIR/hub.toml" <<EOF
[server]
listen = "$HUB_LISTEN"
uds_path = "$RUN_DIR/hub.sock"
uds_mode = "0660"
tls_cert = "$srv_pem"
tls_key = "$srv_key"
http2_keepalive_secs = 20
http2_keepalive_timeout_secs = 45

[storage]
data_dir = "$DATA_DIR/hub"
db_path = "$DATA_DIR/hub/pilotd.db"
sqlite_synchronous = "NORMAL"

[auth]
session_ttl_secs = 28800
login_rate_limit_per_min = 10
trusted_origins = []

[runtime]
status_file = "$RUN_DIR/hub-status.json"
pid_file = "$RUN_DIR/hub.pid"
EOF
    chmod 0640 "$ETC_DIR/hub.toml"
  fi

  if [[ ! -f "$ETC_DIR/agent.toml" ]]; then
    cat >"$ETC_DIR/agent.toml" <<EOF
[node]
node_id = "dev-local"
state_dir = "$DATA_DIR/agent"

[hub]
transport = "uds"
uds_path = "$RUN_DIR/hub.sock"
token_file = "$ETC_DIR/agent.token"
http2_keepalive_secs = 20
http2_keepalive_timeout_secs = 45

[policy]
allow_ebpf_tc = false
allow_ebpf_cgroup = false
allow_conntrack_details = false
allow_domain_tracking = false
probe_targets = []

[limits]
min_interval_ms = 1000
max_boost_ttl_secs = 60
max_flow_entries = 2000

[runtime]
status_file = "$RUN_DIR/agent-status.json"
pid_file = "$RUN_DIR/agent.pid"
EOF
    chmod 0640 "$ETC_DIR/agent.toml"
  fi
}

bootstrap_etc

STAGE_DIR="$(mktemp -d "$TMPDIR/pilotd-deploy.XXXXXX")"
BACKUP_DIR="$STAGE_DIR/backup"
NEW_BIN_DIR="$STAGE_DIR/new"
mkdir -p "$BACKUP_DIR" "$NEW_BIN_DIR"

cleanup_stage() {
  rm -rf "$STAGE_DIR"
}
trap cleanup_stage EXIT

if [[ "$SKIP_BUILD" -eq 1 ]]; then
  install -m 0755 "$PREBUILT_BIN_DIR/pilotd-hub" "$NEW_BIN_DIR/pilotd-hub"
  install -m 0755 "$PREBUILT_BIN_DIR/pilotd-agent" "$NEW_BIN_DIR/pilotd-agent"
else
  PILOTD_GIT_SHA="$TARGET_SHA" PILOTD_GIT_DIRTY="$TARGET_DIRTY" \
    "$SOURCE_DIR/scripts/build.sh" --release --out-bin-dir "$NEW_BIN_DIR"
fi

echo "[deploy] pre-flight check on staged binaries"
"$NEW_BIN_DIR/pilotd-hub" --version-json >/dev/null
"$NEW_BIN_DIR/pilotd-agent" --version-json >/dev/null
"$NEW_BIN_DIR/pilotd-hub" --check-config --config "$ETC_DIR/hub.toml"
"$NEW_BIN_DIR/pilotd-agent" --check-config --config "$ETC_DIR/agent.toml"
STORAGE_BEFORE="$STAGE_DIR/storage-before.json"
"$NEW_BIN_DIR/pilotd-hub" --storage-info --config "$ETC_DIR/hub.toml" >"$STORAGE_BEFORE"
TARGET_STARTED=0

HAD_PREV=0
if [[ -x "$BIN_DIR/pilotd-hub" && -x "$BIN_DIR/pilotd-agent" ]]; then
  HAD_PREV=1
  cp -p "$BIN_DIR/pilotd-hub" "$BACKUP_DIR/pilotd-hub"
  cp -p "$BIN_DIR/pilotd-agent" "$BACKUP_DIR/pilotd-agent"
fi

rollback() {
  echo "[deploy] ROLLBACK triggered" >&2
  "$SOURCE_DIR/scripts/dev-ctl.sh" --runtime-dir "$RUNTIME_DIR" stop "$SERVICE_TARGET" >/dev/null 2>&1 || true
  if jq -e '.database_exists and (.metric_series | not)' "$STORAGE_BEFORE" >/dev/null; then
    local storage_after
    if ! storage_after="$("$NEW_BIN_DIR/pilotd-hub" --storage-info --config "$ETC_DIR/hub.toml")"; then
      echo "[deploy] cannot verify storage schema for rollback" >&2
      return 1
    fi
    if jq -e '.metric_series' <<<"$storage_after" >/dev/null; then
      if [[ "$TARGET_STARTED" -eq 1 ]]; then
        echo "[deploy] keeping the migrated database and matching binaries for recovery after startup" >&2
        return 1
      fi
      "$NEW_BIN_DIR/pilotd-hub" --restore-storage-backup --config "$ETC_DIR/hub.toml"
    fi
  fi
  if [[ "$HAD_PREV" -eq 1 ]]; then
    install -m 0755 "$BACKUP_DIR/pilotd-hub" "$BIN_DIR/pilotd-hub.rollback"
    install -m 0755 "$BACKUP_DIR/pilotd-agent" "$BIN_DIR/pilotd-agent.rollback"
    mv -f "$BIN_DIR/pilotd-hub.rollback" "$BIN_DIR/pilotd-hub"
    mv -f "$BIN_DIR/pilotd-agent.rollback" "$BIN_DIR/pilotd-agent"
    "$SOURCE_DIR/scripts/dev-ctl.sh" --runtime-dir "$RUNTIME_DIR" start "$SERVICE_TARGET"
    "$SOURCE_DIR/scripts/dev-ctl.sh" --runtime-dir "$RUNTIME_DIR" health "$SERVICE_TARGET" >/dev/null
    echo "[deploy] rollback complete; previous binaries restored and healthy" >&2
  else
    rm -f "$BIN_DIR/pilotd-hub" "$BIN_DIR/pilotd-agent"
    echo "[deploy] rollback complete; no previous binaries existed" >&2
  fi
}

"$SOURCE_DIR/scripts/dev-ctl.sh" --runtime-dir "$RUNTIME_DIR" stop "$SERVICE_TARGET"
if ! "$NEW_BIN_DIR/pilotd-hub" --prepare-storage --config "$ETC_DIR/hub.toml"; then
  rollback
  exit 1
fi

install -m 0755 "$NEW_BIN_DIR/pilotd-hub" "$BIN_DIR/pilotd-hub.new"
install -m 0755 "$NEW_BIN_DIR/pilotd-agent" "$BIN_DIR/pilotd-agent.new"
mv -f "$BIN_DIR/pilotd-hub.new" "$BIN_DIR/pilotd-hub"
mv -f "$BIN_DIR/pilotd-agent.new" "$BIN_DIR/pilotd-agent"

if [[ "$INJECT_FAIL_AFTER_INSTALL" -eq 1 ]]; then
  echo "[deploy] simulated failure injected after binary install" >&2
  rollback
  exit 1
fi

TARGET_STARTED=1
if ! "$SOURCE_DIR/scripts/dev-ctl.sh" --runtime-dir "$RUNTIME_DIR" start "$SERVICE_TARGET" \
  || ! "$SOURCE_DIR/scripts/dev-ctl.sh" --runtime-dir "$RUNTIME_DIR" health "$SERVICE_TARGET" >/dev/null; then
  rollback
  exit 1
fi

DEPLOYED_HUB_SHA="$(jq -r '.git_sha' "$RUN_DIR/hub-status.json")"
DEPLOYED_AGENT_SHA=""
if [[ "$SERVICE_TARGET" == all ]]; then
  DEPLOYED_AGENT_SHA="$(jq -r '.git_sha' "$RUN_DIR/agent-status.json")"
fi
if [[ "$DEPLOYED_HUB_SHA" != "$TARGET_SHA" || ( "$SERVICE_TARGET" == all && "$DEPLOYED_AGENT_SHA" != "$TARGET_SHA" ) ]]; then
  echo "error: running git_sha mismatch (expected $TARGET_SHA, hub=$DEPLOYED_HUB_SHA, agent=$DEPLOYED_AGENT_SHA)" >&2
  rollback
  exit 1
fi

# Remove any stray historical binaries so bin/ only holds the current release.
find "$BIN_DIR" -maxdepth 1 -type f ! -name 'pilotd-hub' ! -name 'pilotd-agent' -delete

jq -n \
  --arg sha "$TARGET_SHA" \
  --arg dirty "$TARGET_DIRTY" \
  --arg deployed_at "$(date -u +%Y-%m-%dT%H:%M:%SZ)" \
  --arg hub_version "$("$BIN_DIR/pilotd-hub" --version-json | jq -r '.version')" \
  --arg agent_version "$("$BIN_DIR/pilotd-agent" --version-json | jq -r '.version')" \
  '{git_sha:$sha, dirty:($dirty=="true"), deployed_at:$deployed_at, hub_version:$hub_version, agent_version:$agent_version}' \
  >"$MANIFEST.tmp"
mv -f "$MANIFEST.tmp" "$MANIFEST"

echo "[deploy] SUCCESS sha=$TARGET_SHA runtime=$RUNTIME_DIR"

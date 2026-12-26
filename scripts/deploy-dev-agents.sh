#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
# shellcheck source=lib/env.sh
source "$SCRIPT_DIR/lib/env.sh"

if [[ "${1:-}" == --help ]]; then
  echo "usage: $0 [arch-package-dir]"
  exit 0
fi

PACKAGE_DIR="${1:-$PILOTD_DEV_ROOT/packages/archlinux}"
SSH_CONFIG="$PILOTD_RUNTIME_DIR/etc/agent-vms.ssh-config"
if [[ ! -r "$SSH_CONFIG" ]]; then
  echo "error: development VM SSH configuration is missing: $SSH_CONFIG" >&2
  exit 1
fi

mkdir -p "$PILOTD_RUNTIME_DIR/run"
exec 9>"$PILOTD_RUNTIME_DIR/run/deploy.lock"
flock 9

manifest="$(cat "$PACKAGE_DIR/manifest.json")"
sha="$(jq -er '.git_sha | select(test("^[a-f0-9]{40}$"))' <<<"$manifest")"
arch="$(jq -er '.arch | select(. == "x86_64")' <<<"$manifest")"
version="$(jq -er '.pkgver + "-" + .pkgrel | select(test("^[A-Za-z0-9._-]+$"))' <<<"$manifest")"
package="$(jq -er '.packages[] | select(.name == "pilotd-agent") | .filename' <<<"$manifest")"
digest="$(jq -er '.packages[] | select(.name == "pilotd-agent") | .sha256 | select(test("^[a-f0-9]{64}$"))' <<<"$manifest")"
package_prefix="pilotd-agent-$version-$arch.pkg.tar."
if [[ "$package" != "$package_prefix"* || ! "${package#"$package_prefix"}" =~ ^[A-Za-z0-9]+$ ]]; then
  echo "error: unexpected Agent package name in $PACKAGE_DIR/manifest.json" >&2
  exit 1
fi
(
  cd "$PACKAGE_DIR"
  sha256sum -c SHA256SUMS
  printf '%s  %s\n' "$digest" "$package" | sha256sum -c -
)

ssh_args=(-F "$SSH_CONFIG" -o BatchMode=yes -o StrictHostKeyChecking=yes -o ConnectTimeout=5)
roles=(lan router)
declare -A staging=()
declare -A install=()

cleanup() {
  for role in "${!staging[@]}"; do
    ssh "${ssh_args[@]}" "pilotd-$role" \
      "if test -f '${staging[$role]}/$package'; then unlink '${staging[$role]}/$package'; fi; rmdir '${staging[$role]}'" </dev/null || true
  done
}
trap cleanup EXIT

agent_status() {
  local role="$1" report
  report="$(ssh "${ssh_args[@]}" "pilotd-$role" '
    set -e
    systemctl is-active --quiet pilotd-agent.service
    pid="$(systemctl show -p MainPID --value pilotd-agent.service)"
    sudo -n test "/proc/$pid/exe" -ef /usr/bin/pilotd-agent
    printf "%s\n" "$pid"
    sudo -n cat /var/lib/pilotd/agent/status.json' </dev/null)" || return
  jq -ce --arg sha "$sha" --arg node "dev-arch-$role" --arg pid "${report%%$'\n'*}" \
    'select(.git_sha == $sha and .node_id == $node and .pid == ($pid | tonumber))' \
    <<<"${report#*$'\n'}"
}

wait_for_agent() {
  local role="$1" attempt
  for ((attempt = 0; attempt < 30; attempt++)); do
    if agent_status "$role" |
      jq -e '.state == "ready" and .connected and .acked_seq > 0 and .listening_sockets == 0' >/dev/null; then
      return 0
    fi
    sleep 2
  done
  echo "error: pilotd-$role did not report acknowledged data from Agent $sha" >&2
  return 1
}

# Check both guests before changing either, and stage only the guests that need an update.
for role in "${roles[@]}"; do
  report="$(ssh "${ssh_args[@]}" "pilotd-$role" '
    set -e
    uname -m
    sudo -n test -r /etc/pilotd/agent.toml
    pacman -Q pilotd-agent
    /usr/bin/pilotd-agent --version-json' </dev/null)"
  readarray -t installed <<<"$report"
  if [[ "${installed[0]}" != "$arch" ]]; then
    echo "error: pilotd-$role architecture is ${installed[0]}, expected $arch" >&2
    exit 1
  fi
  current="$(jq -er '.git_sha' <<<"${installed[2]}")"
  if [[ "$current" == "$sha" && "${installed[1]}" == "pilotd-agent $version" ]]; then
    continue
  fi
  if ! git -C "$PILOTD_REPO_ROOT" merge-base --is-ancestor "$current" "$sha"; then
    echo "error: refusing to replace pilotd-$role Agent $current with $sha" >&2
    exit 1
  fi
  install[$role]=1
done

for role in "${roles[@]}"; do
  [[ -n "${install[$role]:-}" ]] || continue
  stage="$(ssh "${ssh_args[@]}" "pilotd-$role" 'mktemp -d /var/tmp/pilotd-agent.XXXXXXXX' </dev/null)"
  [[ "$stage" =~ ^/var/tmp/pilotd-agent\.[A-Za-z0-9]{8}$ ]]
  staging[$role]="$stage"
  scp "${ssh_args[@]}" "$PACKAGE_DIR/$package" "pilotd-$role:$stage/$package"
  ssh "${ssh_args[@]}" "pilotd-$role" "cd '$stage' && printf '%s  %s\\n' '$digest' '$package' | sha256sum -c -" </dev/null
done

for role in "${roles[@]}"; do
  if [[ -n "${install[$role]:-}" ]]; then
    ssh "${ssh_args[@]}" "pilotd-$role" \
      "sudo -n pacman -U --noconfirm '${staging[$role]}/$package'" </dev/null
  fi
  if [[ -n "${install[$role]:-}" ]] || ! agent_status "$role" >/dev/null; then
    ssh "${ssh_args[@]}" "pilotd-$role" \
      'sudo -n systemctl enable pilotd-agent.service && sudo -n systemctl restart pilotd-agent.service' </dev/null
  fi
  wait_for_agent "$role"
  echo "[deploy-dev-agents] pilotd-$role running $sha ($version)"
done

#!/usr/bin/env bash
set -euo pipefail

repo="$(cd "$(dirname "$0")/../.." && pwd)"
fixture="$(mktemp -d "${TMPDIR:-/tmp}/pilotd-dev-agent-update.XXXXXXXX")"
trap 'rm -r -- "$fixture"' EXIT
export FIXTURE="$fixture"
export FIXTURE_SHA="$(git -C "$repo" rev-parse HEAD)"
export PILOTD_RUNTIME_DIR="$fixture/runtime"
mkdir -p "$PILOTD_RUNTIME_DIR/etc" "$fixture/bin" "$fixture/packages"
touch "$PILOTD_RUNTIME_DIR/etc/agent-vms.ssh-config"
export PATH="$fixture/bin:$PATH"

package=pilotd-agent-0.1.0-2-x86_64.pkg.tar.zst
printf '%s\n' 'fixture package' > "$fixture/packages/$package"
(
  cd "$fixture/packages"
  sha256sum "$package" > SHA256SUMS
  jq -n --arg sha "$FIXTURE_SHA" --arg file "$package" --arg digest "$(cut -d ' ' -f 1 SHA256SUMS)" \
    '{git_sha:$sha, arch:"x86_64", pkgver:"0.1.0", pkgrel:"2",
      packages:[{name:"pilotd-agent", filename:$file, sha256:$digest}]}' > manifest.json
)

cat > "$fixture/bin/ssh" <<'MOCK'
#!/usr/bin/env bash
set -euo pipefail
host="${@: -2:1}"
role="${host#pilotd-}"
command="${@: -1}"
case "$command" in
  *"pacman -Q pilotd-agent"*)
    version=0.1.0-1
    if [[ "$role" == lan || -f "$FIXTURE/$role.installed" ]]; then version=0.1.0-2; fi
    printf 'x86_64\npilotd-agent %s\n{"git_sha":"%s"}\n' "$version" "$FIXTURE_SHA"
    ;;
  'mktemp -d /var/tmp/pilotd-agent.XXXXXXXX')
    printf '%s\n' /var/tmp/pilotd-agent.Router01
    ;;
  *"sha256sum -c -"*) ;;
  *"pacman -U --noconfirm"*)
    touch "$FIXTURE/$role.installed"
    printf '%s\n' "install $role" >> "$FIXTURE/events"
    ;;
  *"systemctl restart pilotd-agent.service"*)
    touch "$FIXTURE/$role.restarted"
    printf '%s\n' "restart $role" >> "$FIXTURE/events"
    ;;
  *"systemctl show -p MainPID"*)
    [[ -f "$FIXTURE/$role.restarted" ]]
    printf '42\n{"pid":42,"git_sha":"%s","node_id":"dev-arch-%s","state":"ready","connected":true,"acked_seq":1,"listening_sockets":0}\n' "$FIXTURE_SHA" "$role"
    ;;
  *"rmdir"*) ;;
  *) exit 1 ;;
esac
MOCK
cat > "$fixture/bin/scp" <<'MOCK'
#!/usr/bin/env bash
set -eu
[[ "${@: -1}" == pilotd-router:* ]]
MOCK
chmod 0700 "$fixture/bin/"{ssh,scp}

"$repo/scripts/deploy-dev-agents.sh" "$fixture/packages"
printf '%s\n' 'restart lan' 'install router' 'restart router' | diff - "$fixture/events"

# A verified retry leaves both running processes in place.
"$repo/scripts/deploy-dev-agents.sh" "$fixture/packages"
printf '%s\n' 'restart lan' 'install router' 'restart router' | diff - "$fixture/events"

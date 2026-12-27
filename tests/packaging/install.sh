#!/usr/bin/env bash
set -euo pipefail

source "$(dirname "$0")/../../scripts/lib/env.sh"
installer="$PILOTD_REPO_ROOT/scripts/install.sh"
work="$(mktemp -d "$(realpath "$TMPDIR")/test-install.XXXXXXXX")"
trap 'rm -rf -- "$work"' EXIT
export PATH="$work:$PATH" assets="$work/assets" TMPDIR="$work/tmp"
mkdir "$assets" "$TMPDIR"
cd "$assets"
hub="pilotd-hub-1.2.3-4-$(uname -m).pkg.tar.zst"
agent="pilotd-agent-1.2.3-4-$(uname -m).pkg.tar.zst"
echo hub >"$hub"
echo agent >"$agent"
sha256sum "$hub" "$agent" >SHA256SUMS

cat >"$work/curl" <<'MOCK'
#!/usr/bin/env bash
set -eu
url="${!#}"
file="${url##*/}"
[[ "$5" == -o && "$6" == "$file" ]]
[[ "$url" == "https://github.com/xingjianxu/pilotd/releases/latest/download/$file" ]]
echo "$file" >>"$assets/downloads"
cp "$assets/$file" "$file"
MOCK
cat >"$work/pacman" <<'MOCK'
#!/usr/bin/env bash
echo "$*" >>"$assets/transactions"
exit "${PACMAN_STATUS:-0}"
MOCK
printf '#!/usr/bin/env bash\nexec "$@"\n' >"$work/sudo"
chmod +x "$work"/{curl,pacman,sudo}
for tool in curl pacman sudo; do
  [[ "$(command -v "$tool")" == "$work/$tool" ]]
done

# Feed the script on stdin exactly as in the README.
for target in default all hub agent; do
  args=("$target")
  case "$target" in
    default) args=(); expected=("$hub" "$agent") ;;
    all) expected=("$hub" "$agent") ;;
    hub) expected=("$hub") ;;
    agent) expected=("$agent") ;;
  esac
  : >downloads
  : >transactions
  bash -s -- "${args[@]}" <"$installer" >/dev/null
  printf '%s\n' SHA256SUMS "${expected[@]}" | diff -u - downloads
  echo "-U --noconfirm ${expected[*]}" | diff -u - transactions
  [[ -z "$(ls -A "$TMPDIR")" ]]
done

reject() {
  : >downloads
  : >transactions
  if bash -s -- "$@" <"$installer" >"$work/output" 2>&1; then
    echo "unexpected install success: $*" >&2
    exit 1
  fi
  [[ ! -s transactions && -z "$(ls -A "$TMPDIR")" ]]
}

reject bogus
[[ ! -s downloads ]]
reject agent hub
[[ ! -s downloads ]]
mv SHA256SUMS original
reject
sed "s/$(uname -m)/other/g" original >SHA256SUMS
reject
cat original original >SHA256SUMS
reject agent
mv original SHA256SUMS
rm "$agent"
reject
echo damaged >"$agent"
reject
if PACMAN_STATUS=1 bash -s -- hub <"$installer" >/dev/null; then exit 1; fi
grep -Fxq -- "-U --noconfirm $hub" transactions
echo "[install] PASS"

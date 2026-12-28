#!/usr/bin/env bash
# Use a private Hub and Agent with the current host's read-only hardware inventory.
set -euo pipefail
if [[ "${PILOTD_TEST_HARDWARE_ASSETS:-}" != 1 ]]; then
  echo "SKIP hardware assets E2E (set PILOTD_TEST_HARDWARE_ASSETS=1)"
  exit 0
fi
source "$(dirname "$0")/../../scripts/lib/env.sh"
cd "$PILOTD_REPO_ROOT"
bin="${PILOTD_TEST_BIN_DIR:-$CARGO_TARGET_DIR/debug}"
umask 077
root="$(mktemp -d "$TMPDIR/assets.XXXXXXXX")"
agent=""
stop_agent() {
  if [[ -n "$agent" ]]; then
    kill -CONT "$agent" 2>/dev/null || true
    kill "$agent" 2>/dev/null || true
    wait "$agent" || true
    agent=""
  fi
}
cleanup() {
  stop_agent
  ./scripts/dev-ctl.sh --runtime-dir "$root" stop hub >/dev/null
  rm -rf "$root"
}
trap cleanup EXIT
trap 'echo "Hardware assets test failed on line $LINENO" >&2' ERR

mkdir -p "$root/etc"
touch "$root/etc/agent-vms.ssh-config"
port="$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1])')"
./scripts/deploy-dev.sh --runtime-dir "$root" --prebuilt-bin-dir "$bin" --hub-listen "127.0.0.1:$port"
url="http://127.0.0.1:$port/api/v1"
api() {
  curl -fsS --max-time 12 --noproxy '*' \
    -b "$root/cookies" -H 'Content-Type: application/json' "$@"
}
csrf="$(api -c "$root/cookies" -d '{"password":"1"}' "$url/auth/login" | jq -er .csrf_token)"
api -H "X-CSRF-Token: $csrf" -d '{"node_id":"dev-local","label":"isolated"}' "$url/tokens" |
  jq -er .token >"$root/etc/agent.token"
snapshot="$url/nodes/dev-local/hardware-assets"
start_agent() {
  "${1:-$root/bin/pilotd-agent}" --config "$root/etc/agent.toml" >>"$root/logs/agent.log" 2>&1 &
  agent=$!
}
wait_for() {
  for _ in {1..80}; do
    if api --no-fail "$snapshot" | jq -e "$1" >/dev/null; then return; fi
    sleep .2
  done
  return 1
}
if [[ -n "${PILOTD_TEST_PRE_ASSETS_AGENT:-}" ]]; then
  start_agent "$PILOTD_TEST_PRE_ASSETS_AGENT"
  wait_for '.error=="unsupported"'
  stop_agent
  wait_for '.error=="offline"'
  echo "Legacy Agent compatibility passed"
fi
# Check local read-only sources without printing any machine identifiers.
start_agent
wait_for '.collected_at_secs > 0 and (.identifiers_allowed|not) and
  (.system.arch | length)>0 and all(.nics[]; .mac=="") and all(.memory[]; .serial=="")'
sleep 1.1
api "$snapshot" | python3 -c '
import json, pathlib, sys
s = json.load(sys.stdin)
p = pathlib.Path
cpu = [l.split(":",1)[1].strip() for l in p("/proc/cpuinfo").read_text().splitlines() if l.startswith("model name")]
if cpu:
    assert cpu[0] in s["system"]["cpu_model"]
for row in s["pci"]:
    device = p("/sys/bus/pci/devices") / row["address"]
    assert int(row["vendor_id"],16)==int((device/"vendor").read_text(),16)
for row in s["nics"]:
    assert (p("/sys/class/net") / row["name"] / "device").exists()
print("Hardware read-only comparison passed")
'
stop_agent
wait_for '.error=="offline"'
# Synthetic records keep the opt-in test independent of host serials and privileges.
sys="$root/sys"
mkdir -p "$sys"/{class/dmi/id,firmware/dmi/tables,firmware/efi,class/net/enx021337992281,bus/usb/devices/1-3,bus/usb/devices/1-3:1.0}
echo TestBoard >"$sys/class/dmi/id/board_name"
echo ASSET-PRIVATE-BOARD >"$sys/class/dmi/id/board_serial"
echo 43210000-0000-4000-8000-000000000087 >"$sys/class/dmi/id/product_uuid"
echo TEST-BIOS >"$sys/class/dmi/id/bios_version"
echo 27 >"$sys/class/net/enx021337992281/ifindex"
echo 02:13:37:99:22:81 >"$sys/class/net/enx021337992281/address"
echo aaaa >"$sys/bus/usb/devices/1-3/idVendor"
echo bbbb >"$sys/bus/usb/devices/1-3/idProduct"
echo ASSET-PRIVATE-USB >"$sys/bus/usb/devices/1-3/serial"
ln -s usbhid "$sys/bus/usb/devices/1-3:1.0/driver"
python3 - "$sys" <<'PY'
import pathlib, sys
root=pathlib.Path(sys.argv[1])
records=bytearray()
for i in range(2):
    record=bytearray(34)
    record[0:2]=bytes([17,34])
    record[12:14]=(0 if i else 8192).to_bytes(2,"little")
    record[14]=9
    record[16]=1
    if not i:
        record[18]=0x1a
        record[24]=2
        record[21:23]=(3200).to_bytes(2,"little")
    records.extend(record + (b"DIMM2\0\0" if i else b"DIMM1\0ASSET-PRIVATE-RAM\0\0"))
(root/"firmware/dmi/tables/DMI").write_bytes(records)
for i in range(23):
    dev=root/"bus/pci/devices"/f"0000:01:{i:02x}.0"
    dev.mkdir(parents=True)
    (dev/"vendor").write_text("0x1234")
    (dev/"device").write_text("0x5678")
    (dev/"driver").symlink_to("testnic")
    if not i:
        (root/"class/net/enx021337992281/device").symlink_to(dev)
PY
printf '\n[collector]\nsys_root = "%s"\n' "$sys" >>"$root/etc/agent.toml"
start_agent
wait_for '.system.board_model=="TestBoard" and .system.uuid=="" and .system.board_serial==""
  and .usb[0].serial=="" and .memory[0].serial=="" and .nics[0].name=="ifindex 27" and .nics[0].mac==""'
stop_agent
wait_for '.error=="offline"'
sed -i '/^\[policy\]/a allow_hardware_identifiers = true' "$root/etc/agent.toml"
start_agent
wait_for '.identifiers_allowed and .system.board_serial=="ASSET-PRIVATE-BOARD" and
  .usb[0].drivers=="usbhid" and .memory[0].size_bytes==8589934592 and .memory[1].present==false and
  .memory[0].serial=="ASSET-PRIVATE-RAM" and .nics[0].name=="enx021337992281" and
  .nics[0].mac=="02:13:37:99:22:81"'
if [[ -n "${PILOTD_PLAYWRIGHT_CORE:-}" ]]; then
  sleep 1.1
  node tests/e2e/hardware-assets-browser.cjs "http://127.0.0.1:$port" "$root"
fi
kill -STOP "$agent"
api --no-fail "$snapshot" | jq -e '.error=="timeout"' >/dev/null
echo RecoveredBoard >"$sys/class/dmi/id/board_name"
kill -CONT "$agent"
wait_for '.system.board_model=="RecoveredBoard"'
stop_agent
wait_for '.error=="offline"'
sed -i 's/allow_hardware_identifiers = true/allow_hardware_identifiers = false/' "$root/etc/agent.toml"
start_agent
wait_for '(.identifiers_allowed|not) and .system.board_serial=="" and
  .memory[0].serial=="" and .nics[0].name=="ifindex 27" and .nics[0].mac==""'
stop_agent
wait_for '.error=="offline"'
sed -i '/^\[policy\]/a allow_hardware_query = false' "$root/etc/agent.toml"
start_agent
wait_for '.error=="denied" and (has("system")|not)'
if grep -aFrql -e ASSET-PRIVATE -e 43210000-0000-4000-8000-000000000087 "$root"/{data,run,logs}; then
  echo "Hardware identifiers leaked to persistent data" >&2
  exit 1
fi
echo "Hardware assets and local policy E2E PASS"

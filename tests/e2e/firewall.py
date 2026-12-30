"""Exercise the live firewall REST API and kernel in a private test namespace."""

from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, contextmanager
from http.cookiejar import CookieJar
from pathlib import Path
import copy
import json
import os
import socket
import subprocess
import sys
import time
from urllib.error import HTTPError, URLError
from urllib.request import HTTPCookieProcessor, ProxyHandler, Request, build_opener


NODE = "/api/v1/nodes/dev-local"
FIREWALL = NODE + "/firewall"
FOREIGN_TABLE = "fixture_firewall"
LOCAL_IP = "192.0.2.1"
PEER_IP = "192.0.2.2"
LOCAL_IPV6 = "2001:db8::1"
PEER_IPV6 = "2001:db8::2"
DENIED_PORT = 41901
NAT_PORT = 41902
ECHO_PORT = 41903
MANAGED_INPUT = 41904
MANAGED_DNAT = 41905
MANAGED_DNAT_V6 = 41906


def command(*args, data=None):
    return subprocess.check_output(args, input=data, text=True, timeout=12)


def nft(*args):
    return command("nft", *args)


def nft_json(*args):
    return json.loads(nft("-j", *args))["nftables"][1:]


def eventually(label, probe, seconds=15):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        try:
            result = probe()
            if result:
                return result
        except (ConnectionError, URLError):
            pass
        time.sleep(0.15)
    raise AssertionError(f"Timed out waiting for {label}")


@contextmanager
def process(*args, log=None, pass_fds=()):
    with subprocess.Popen(args, stdout=log, stderr=subprocess.STDOUT, pass_fds=pass_fds) as child:
        try:
            yield child
        finally:
            stop(child)


def stop(child, hard=False):
    if child.poll() is None:
        if hard:
            child.kill()
        else:
            child.terminate()
        try:
            child.wait(timeout=5)
        except subprocess.TimeoutExpired:
            child.kill()
            child.wait()


class Api:
    def __init__(self, origin):
        self.origin = origin
        self.http = build_opener(ProxyHandler({}), HTTPCookieProcessor(CookieJar()))
        self.csrf = ""

    def call(self, path, payload=None, csrf=True):
        data = None if payload is None else json.dumps(payload).encode()
        headers = {"Content-Type": "application/json"} if data is not None else {}
        if data is not None and csrf and self.csrf:
            headers["X-CSRF-Token"] = self.csrf
        request = Request(self.origin + path, data=data, headers=headers)
        try:
            response = self.http.open(request, timeout=12)
        except HTTPError as error:
            response = error
        with response:
            raw = response.read()
            body = json.loads(raw) if raw else {}
            return response.status, body, response.headers

    def login(self):
        status, reply, _ = self.call("/api/v1/auth/login", {"password": "1"})
        assert status == 200
        self.csrf = reply["csrf_token"]

    def snapshot(self):
        def read():
            status, body, headers = self.call(FIREWALL)
            if status == 429:
                return None
            assert status == 200, f"firewall snapshot failed: HTTP {status} {body.get('error')}"
            assert headers["Cache-Control"] == "no-store"
            return body
        return eventually("firewall snapshot outside the rate limit", read)

    def wait_snapshot(self, label, predicate, seconds=15):
        last = None

        def match():
            nonlocal last
            status, body, _ = self.call(FIREWALL)
            if status != 429 or last is None:
                last = (status, body.get("error"))
            return body if status == 200 and predicate(body) else None

        try:
            return eventually(label, match, seconds)
        except AssertionError as error:
            raise AssertionError(f"{error} (last firewall response: {last})") from error

    def request(self, action, **fields):
        return self.call(FIREWALL, {"action": action, **fields})[:2]

    def write(self, action, **fields):
        status, body = self.request(action, **fields)
        assert status == 200, f"{action} failed: HTTP {status} {body.get('error')}"
        return body

    def expect_rejected(self, action, **fields):
        status, body = self.request(action, **fields)
        assert 400 <= status < 500, f"{action} was not rejected: HTTP {status} {body.get('error')}"

    def wait_error(self, expected):
        eventually(expected, lambda: self.call(FIREWALL)[1].get("error") == expected)


def isolate_journal(root):
    target = Path("/run/log/journal")
    other = Path("/var/log/journal")
    empty = root / "empty-journal"
    seeded = root / "fixture-journal"
    empty.mkdir()
    seeded.mkdir()
    journal_remote = os.environ.get("PILOTD_TEST_JOURNAL_REMOTE")
    if journal_remote and (target.is_dir() or other.is_dir()):
        machine = Path("/etc/machine-id").read_text().strip()
        boot = Path("/proc/sys/kernel/random/boot_id").read_text().strip().replace("-", "")
        logdir = seeded / machine
        logdir.mkdir()
        now = time.time_ns() // 1000
        lines = [
            (now, "kernel", f"pilotd-drop IN=fw0 OUT= SRC={PEER_IP} DST={LOCAL_IP} PROTO=UDP SPT=51432 DPT={DENIED_PORT}"),
            (now + 1, "kernel", f"pilotd-reject IN=fw0 OUT= SRC={PEER_IP} DST={LOCAL_IP} PROTO=UDP SPT=51433 DPT={DENIED_PORT}"),
            (now + 2, "kernel", f"pilotd-drop IN=fw0 OUT= SRC=192.0.2.99 DST={LOCAL_IP} PROTO=TCP SPT=51434 DPT=41800"),
            (now + 3, "stdout", "pilotd-drop IN=fw0 SRC=192.0.2.99 PROTO=TCP DPT=41800"),
            (now + 4, "kernel", "ordinary-firewall-private IN=fw0 SRC=192.0.2.99 PROTO=TCP DPT=41800"),
            (now - 7200_000_000, "kernel", "pilotd-drop IN=fw0 SRC=192.0.2.99 PROTO=TCP DPT=41800"),
        ]
        export = "".join(
            f"__REALTIME_TIMESTAMP={stamp}\n_BOOT_ID={boot}\n_MACHINE_ID={machine}\n"
            f"_TRANSPORT={transport}\nMESSAGE={message}\n\n"
            for stamp, transport, message in sorted(lines)
        )
        command(journal_remote, "--output", str(logdir / "system.journal"), "-", data=export)
    else:
        print("SKIP seeded journal ranking (systemd-journal-remote and an existing journal mount point required)")
        journal_remote = None
    populated = target if target.is_dir() else other
    for directory in (target, other):
        if directory.is_dir():
            command("mount", "--bind", str(seeded if directory == populated else empty), str(directory))
    return bool(journal_remote)


class Network:
    def __init__(self, peer):
        self.enter = ("nsenter", "-t", str(peer.pid), "-n", "--")
        current = os.readlink("/proc/self/ns/net")
        eventually("peer network namespace", lambda: os.readlink(f"/proc/{peer.pid}/ns/net") != current)
        command("ip", "link", "set", "lo", "up")
        command("ip", "link", "add", "fw0", "type", "veth", "peer", "name", "client0",
                "netns", str(peer.pid))
        command("ip", "address", "add", LOCAL_IP + "/24", "dev", "fw0")
        command("ip", "-6", "address", "add", LOCAL_IPV6 + "/64", "dev", "fw0", "nodad")
        command("ip", "link", "set", "fw0", "up")
        command(*self.enter, "ip", "address", "add", PEER_IP + "/24", "dev", "client0")
        command(*self.enter, "ip", "-6", "address", "add", PEER_IPV6 + "/64", "dev", "client0", "nodad")
        command(*self.enter, "ip", "link", "set", "client0", "up")
        command("nft", "-f", "-", data=f"""
table inet {FOREIGN_TABLE} {{
    set clients {{ type ipv4_addr; elements = {{ {PEER_IP} }} }}
    set clients_by_expression {{ typeof ip saddr; elements = {{ {PEER_IP} }} }}
    chain input {{
        type filter hook input priority 0; policy accept;
        ip saddr @clients udp dport {DENIED_PORT} counter drop comment "fixture-drop"
        ip saddr @clients udp dport 41950 drop comment "fixture-unmetered"
    }}
}}
table ip fixture_nat {{
    chain pre {{
        type nat hook prerouting priority -100; policy accept;
        iifname "fw0" udp dport {NAT_PORT} dnat to {LOCAL_IP}:{ECHO_PORT}
    }}
}}
""")

    def send(self, port, *, want_echo=False, packets=1, destination=LOCAL_IP):
        # A fresh source port for each call avoids stale Conntrack NAT state.
        command(*self.enter, sys.executable, "-c", """
import socket, sys
destination, port, packets, want_echo = sys.argv[1:]
family = socket.AF_INET6 if ":" in destination else socket.AF_INET
with socket.socket(family, socket.SOCK_DGRAM) as client:
    client.settimeout(1)
    client.connect((destination, int(port)))
    for _ in range(int(packets)):
        client.send(b"pilotd-test")
    if want_echo == "True":
        assert client.recv(64) == b"pilotd-test"
    else:
        try:
            client.recv(64)
        except socket.timeout:
            pass
        else:
            raise AssertionError("blocked datagram reached the echo service")
""", destination, str(port), str(packets), str(want_echo))

    def foreign_rules(self):
        return [nft_json("list", "table", family, table) for family, table in
                (("inet", FOREIGN_TABLE), ("ip", "fixture_nat"))]


def start_agent(stack, root, binary, *, read=True, management=False, logs=False, cap=True, old=False):
    config = root / "agent.toml"
    config.write_text(f"""
[node]
node_id = "dev-local"
state_dir = "{root}/agent"
[hub]
transport = "uds"
uds_path = "{root}/hub.sock"
token_file = "{root}/agent.token"
[collector]
enable_all_by_default = false
systemd_units = []
[transport]
reconnect_backoff_max_ms = 1500
[policy]
allow_conntrack_details = true
allow_ebpf_tc = false
allow_ebpf_cgroup = false
allow_domain_tracking = false
""")
    if not old:
        with config.open("a") as file:
            file.write(f"""allow_firewall = {str(read).lower()}
allow_firewall_management = {str(management).lower()}
allow_firewall_logs = {str(logs).lower()}
""")
    log = stack.enter_context((root / "agent.log").open("ab"))
    prefix = () if cap else ("setpriv", "--bounding-set=-net_admin", "--inh-caps=-net_admin",
                             "--ambient-caps=-net_admin", "--")
    return stack.enter_context(process(*prefix, str(binary), "--config", str(config), log=log))


def read_snapshot(api, network, seeded):
    before = api.wait_snapshot("nftables snapshot", lambda value: value.get("ruleset"))
    ruleset = before["ruleset"]
    assert before["collected_at_secs"] > 0 and ruleset["collected_at_ms"] > 0
    assert ruleset["fingerprint"] and not ruleset["truncated"]
    assert before["management"] is None
    assert any(t["name"] == FOREIGN_TABLE for t in ruleset["tables"])
    assert any(c["table"] == FOREIGN_TABLE and c["name"] == "input" for c in ruleset["chains"])
    clients = next(s for s in ruleset["sets"] if s["name"] == "clients")
    assert PEER_IP in clients["elem"]
    by_expression = next(s for s in ruleset["sets"] if s["name"] == "clients_by_expression")
    kernel_set = next(entry["set"] for entry in
                      nft_json("list", "set", "inet", FOREIGN_TABLE, "clients_by_expression")
                      if "set" in entry)
    assert by_expression["type"] == kernel_set["type"] and PEER_IP in by_expression["elem"]
    for comment in ("fixture-drop", "fixture-unmetered"):
        rule = next(r for r in ruleset["rules"] if r.get("comment") == comment)
        if comment == "fixture-drop":
            assert rule["counter"] == {"packets": "0", "bytes": "0"} and rule["verdict_counted"]
        else:
            assert rule["counter"] is None and not rule["verdict_counted"]
    network.send(DENIED_PORT, packets=3)
    after = api.snapshot()["ruleset"]
    assert after["fingerprint"] == ruleset["fingerprint"], "counter update changed ruleset fingerprint"
    rule = next(r for r in after["rules"] if r.get("comment") == "fixture-drop")
    kernel_rule = next(r["rule"] for r in nft_json("list", "chain", "inet", FOREIGN_TABLE, "input")
                       if r.get("rule", {}).get("comment") == "fixture-drop")
    counter = next(e["counter"] for e in kernel_rule["expr"] if "counter" in e)
    assert counter["packets"] == 3 and counter["bytes"] > 0
    assert rule["counter"] == {k: str(v) for k, v in counter.items()}
    drop = after["verdicts"]["drop"]
    assert drop["packets"] == "3" and drop["bytes"] == str(counter["bytes"])
    assert drop["rules"] == 2 and drop["counted_rules"] == 1
    nft("add", "chain", "inet", FOREIGN_TABLE, "new_chain")
    changed = api.snapshot()
    assert changed["ruleset"]["fingerprint"] != after["fingerprint"]
    assert any(c["name"] == "new_chain" for c in changed["ruleset"]["chains"])
    if seeded:
        logs = changed["logs"]
        assert logs["total"] == 3 and not logs["truncated"] and not logs["error"], logs
        assert logs["sources"][0] == {"name": PEER_IP, "count": 2}, logs
        assert logs["ports"][0] == {"name": f"UDP/{DENIED_PORT}", "count": 2}, logs
    members = ", ".join(f"198.18.{index // 256}.{index % 256}" for index in range(6000))
    command("nft", "-f", "-", data=f"""
add set inet {FOREIGN_TABLE} large_set {{ type ipv4_addr; }}
add element inet {FOREIGN_TABLE} large_set {{ {members} }}
""")
    partial = api.snapshot()["ruleset"]
    assert partial["truncated"] and partial["fingerprint"] is None
    large = next(s for s in partial["sets"] if s["name"] == "large_set")
    assert large["elements_omitted"] > 0
    assert len(large["elem"]) + large["elements_omitted"] == 6000
    nft("delete", "set", "inet", FOREIGN_TABLE, "large_set")
    print("PASS rules, sets, oversized-set truncation, verdict coverage, native counters and ruleset change")
    if seeded:
        print("PASS fixture journal source and port rankings with time/transport/prefix filtering")


def managed(api):
    return api.snapshot()["management"]


def confirm(api, config):
    preview = api.write("preview", config=config)
    assert preview["ticket"] and preview["config"] == config
    applied = api.write("apply", ticket=preview["ticket"])
    assert applied["ticket"] and applied["confirm_by"] > time.time()
    api.write("confirm", ticket=applied["ticket"])


def test_management(stack, root, binary, api, other, network, agent, seeded, hub_process, start_hub):
    initial = managed(api)["config"]
    original_foreign = network.foreign_rules()
    # If an administrator already owns a table with the reserved name,
    # preview/apply must preserve it and reject the operation.
    nft("add", "table", "inet", "pilotd")
    collision = nft_json("list", "table", "inet", "pilotd")
    occupied = copy.deepcopy(initial)
    occupied["rules"] = [{"chain": "input", "action": "drop", "protocol": "udp",
                          "source": None, "destination": None, "port": MANAGED_INPUT}]
    status, reply = api.request("preview", config=occupied)
    assert status == 409 and reply.get("error") == "conflict", (status, reply.get("error"))
    assert nft_json("list", "table", "inet", "pilotd") == collision
    nft("delete", "table", "inet", "pilotd")
    config = copy.deepcopy(occupied)
    config["forwards"] = [{
        "ingress": "fw0", "protocol": "udp", "listen_port": MANAGED_DNAT,
        "destination": LOCAL_IP, "destination_port": ECHO_PORT,
    }, {
        "ingress": "fw0", "protocol": "udp", "listen_port": MANAGED_DNAT_V6,
        "destination": LOCAL_IPV6, "destination_port": ECHO_PORT,
    }]
    config["denylist"] = ["192.0.2.0/24"]
    config["allowlist"] = [PEER_IP]

    # Validate that malformed option values never become part of a command.
    invalid = copy.deepcopy(config)
    invalid["forwards"][0]["ingress"] = 'fw0"; flush ruleset'
    api.expect_rejected("preview", config=invalid)
    tables = nft_json("list", "tables")
    preview = api.write("preview", config=config)
    assert nft_json("list", "tables") == tables
    status, reply = other.request("apply", ticket=preview["ticket"])
    assert status == 403 and reply.get("error") == "denied"
    with ThreadPoolExecutor(max_workers=2) as pool:
        replies = list(pool.map(lambda _: api.request("apply", ticket=preview["ticket"]), range(2)))
    assert sum(status == 200 for status, _ in replies) == 1, [status for status, _ in replies]
    pending = next(body for status, body in replies if status == 200)
    assert pending["confirm_by"] > time.time()
    assert managed(api)["pending"]
    status, reply = other.request("confirm", ticket=pending["ticket"])
    assert status == 403 and reply.get("error") == "denied"
    api.write("confirm", ticket=pending["ticket"])
    api.expect_rejected("apply", ticket=preview["ticket"])
    assert managed(api)["pending"] is None
    assert network.foreign_rules() == original_foreign

    # Whitelist is evaluated before denylist, and traffic actually crosses
    # the prerouting hook and is delivered to the configured UDP socket.
    network.send(MANAGED_DNAT, want_echo=True)
    network.send(MANAGED_DNAT_V6, destination=LOCAL_IPV6, want_echo=True)
    network.send(MANAGED_INPUT, want_echo=True)
    confirmed = managed(api)["config"]
    assert confirmed["allowlist"] == config["allowlist"]
    without_allow = copy.deepcopy(confirmed)
    without_allow["allowlist"] = []
    preview = api.write("preview", config=without_allow)
    nft("add", "chain", "inet", "pilotd", "local_change")
    status, reply = api.request("apply", ticket=preview["ticket"])
    assert status == 409 and reply.get("error") == "conflict", (status, reply.get("error"))
    assert any(c.get("chain", {}).get("name") == "local_change"
               for c in nft_json("list", "table", "inet", "pilotd"))
    nft("delete", "chain", "inet", "pilotd", "local_change")
    confirm(api, without_allow)
    network.send(MANAGED_DNAT)
    restored = api.write("restore")
    assert restored["config"] == confirmed
    applied = api.write("apply", ticket=restored["ticket"])
    api.write("confirm", ticket=applied["ticket"])
    network.send(MANAGED_DNAT, want_echo=True)

    without_lists = copy.deepcopy(confirmed)
    without_lists["allowlist"] = []
    without_lists["denylist"] = []
    preview = api.write("preview", config=without_lists)
    pending = api.write("apply", ticket=preview["ticket"])
    network.send(ECHO_PORT, want_echo=True)
    network.send(MANAGED_INPUT)
    api.write("rollback", ticket=pending["ticket"])
    network.send(MANAGED_INPUT, want_echo=True)

    preview = api.write("preview", config=without_allow)
    pending = api.write("apply", ticket=preview["ticket"])
    api.write("rollback", ticket=pending["ticket"])
    assert managed(api)["config"] == confirmed
    api.expect_rejected("confirm", ticket=pending["ticket"])

    # Hard exit leaves the kernel candidate in place until the same Agent's
    # startup recovery replaces it using its durable confirmed state.
    preview = api.write("preview", config=without_allow)
    pending = api.write("apply", ticket=preview["ticket"])
    network.send(MANAGED_DNAT)
    stop(agent, hard=True)
    api.wait_error("offline")
    agent = start_agent(stack, root, binary, management=True, logs=seeded)
    api.wait_snapshot("restart rollback", lambda s: (
        (m := s.get("management")) and m["config"] == confirmed and m["pending"] is None
    ))
    api.expect_rejected("confirm", ticket=pending["ticket"])
    network.send(MANAGED_DNAT, want_echo=True)

    # On revocation an unconfirmed trial must be rolled back before any new
    # write is accepted, even when neither reads nor management are allowed.
    preview = api.write("preview", config=without_allow)
    pending = api.write("apply", ticket=preview["ticket"])
    stop(agent, hard=True)
    api.wait_error("offline")
    agent = start_agent(stack, root, binary, read=False)
    api.wait_error("denied")
    api.expect_rejected("confirm", ticket=pending["ticket"])
    eventually("revocation rollback", lambda: any(
        item.get("set", {}).get("name") == "allow4"
        for item in nft_json("list", "table", "inet", "pilotd")
    ))
    network.send(MANAGED_DNAT, want_echo=True)
    stop(agent)
    api.wait_error("offline")

    # Simulate boot with a fresh ruleset and the last boot's on-disk state.
    state_path = root / "agent" / "firewall" / "state.json"
    state = json.loads(state_path.read_text())
    state["network"]["boot"] = "00000000-0000-0000-0000-000000000000"
    state_path.write_text(json.dumps(state))
    nft("delete", "table", "inet", "pilotd")
    agent = start_agent(stack, root, binary, management=True, logs=seeded)
    api.wait_snapshot("simulated boot recovery", lambda s: (
        (m := s.get("management")) and not m.get("error") and m["config"] == confirmed
        and m["audit"][-1]["action"] == "recovered"
    ))
    network.send(MANAGED_DNAT, want_echo=True)
    print("PASS revocation rollback and simulated boot recovery")

    # After an external reset an explicit preview must be required. Cancelling
    # the re-creation restores absence, while keeping the saved configuration.
    nft("delete", "table", "inet", "pilotd")
    assert managed(api)["missing"] is True
    api.expect_rejected("preview", config=confirmed)
    for action in ["rollback", "confirm"]:
        preview = api.write("preview", config=confirmed, recreate=True)
        pending = api.write("apply", ticket=preview["ticket"])
        result = api.write(action, ticket=pending["ticket"])["management"]
        if action == "rollback":
            assert result["missing"] and managed(api)["config"] == confirmed
        else:
            assert not result.get("missing")
    api.expect_rejected("preview", config=confirmed, recreate=True)
    network.send(MANAGED_DNAT, want_echo=True)
    print("PASS explicit re-creation of missing table and rollback to absence")

    # Leave a candidate unconfirmed, take the Hub offline and check that the
    # Agent restores connectivity before the management channel comes back.
    preview = api.write("preview", config=without_allow)
    pending = api.write("apply", ticket=preview["ticket"])
    network.send(MANAGED_DNAT)
    stop(hub_process)
    time.sleep(max(0, pending["confirm_by"] - time.time()) + 2)
    network.send(MANAGED_DNAT, want_echo=True)
    start_hub()
    eventually("Hub restart", lambda: api.call("/healthz")[0] == 200)
    api.login()
    m = api.wait_snapshot("Agent reconnected after timeout", lambda s: s.get("management"))["management"]
    assert m["config"] == confirmed and m["pending"] is None and m["audit"]
    actions = [entry["action"] for entry in m["audit"]]
    assert "applied" in actions and "confirmed" in actions and actions.count("rolled_back") >= 3
    api.expect_rejected("confirm", ticket=pending["ticket"])
    assert network.foreign_rules() == original_foreign
    print("PASS preview, foreign-table collision, validation, concurrent application, CSRF actor binding, "
          "DNAT, address lists, backup restore, explicit rollback, hard-restart recovery and timeout rollback")
    return agent


def run(root, bin_dir):
    assert os.getpid() == 1, "Run via tests/e2e/firewall.sh in private namespaces"
    seeded = isolate_journal(root)
    hub = bin_dir / "pilotd-hub"
    agent_binary = bin_dir / "pilotd-agent"
    with ExitStack() as stack:
        peer = stack.enter_context(process("unshare", "--net", "--", "sleep", "240"))
        network = Network(peer)
        sockets = []
        for family, address, port in ((socket.AF_INET, LOCAL_IP, ECHO_PORT),
                                      (socket.AF_INET, LOCAL_IP, MANAGED_INPUT),
                                      (socket.AF_INET6, LOCAL_IPV6, ECHO_PORT)):
            sock = stack.enter_context(socket.socket(family, socket.SOCK_DGRAM))
            sock.bind((address, port))
            sockets.append(sock)
        fds = tuple(sock.fileno() for sock in sockets)
        # The fixture receives only traffic delivered by the router.
        stack.enter_context(process(sys.executable, "-c", """
import select, socket, sys
sockets = [socket.socket(fileno=int(fd)) for fd in sys.argv[1:]]
while True:
    for sock in select.select(sockets, [], [])[0]:
        data, source = sock.recvfrom(128)
        sock.sendto(data, source)
""", *map(str, fds), pass_fds=fds))

        with socket.socket() as listener:
            listener.bind(("127.0.0.1", 0))
            port = listener.getsockname()[1]
        (root / "hub-data").mkdir()
        hub_config = root / "hub.toml"
        hub_config.write_text(f"""
[server]
listen = "127.0.0.1:{port}"
uds_path = "{root}/hub.sock"
[storage]
data_dir = "{root}/hub-data"
db_path = "{root}/hub-data/pilotd.db"
""")
        hub_log = stack.enter_context((root / "hub.log").open("ab"))
        def start_hub():
            return stack.enter_context(process(str(hub), "--config", str(hub_config), log=hub_log))

        hub_process = start_hub()
        origin = f"http://127.0.0.1:{port}"
        api = Api(origin)
        eventually("Hub health check", lambda: api.call("/healthz")[0] == 200)
        assert api.call(FIREWALL)[0] == 401
        api.login()
        other = Api(origin)
        other.login()
        status, token, _ = api.call("/api/v1/tokens", {"node_id": "dev-local", "label": "isolated firewall e2e"})
        assert status == 201, status
        (root / "agent").mkdir()
        (root / "agent.token").write_text(token["token"] + "\n")
        api.wait_error("not_found")
        old = os.environ.get("PILOTD_TEST_PRE_FIREWALL_AGENT")
        if old:
            agent = start_agent(stack, root, Path(old), old=True)
            api.wait_error("unsupported")
            stop(agent)
            api.wait_error("offline")

        agent = start_agent(stack, root, agent_binary, logs=seeded)
        read_snapshot(api, network, seeded)
        assert api.call(FIREWALL, {"action": "preview", "config": {}}, csrf=False)[0] == 403
        status, reply = api.request("preview", config={})
        assert status == 403 and reply.get("error") == "denied", (status, reply.get("error"))
        stop(agent)
        api.wait_error("offline")

        agent = start_agent(stack, root, agent_binary, read=False)
        api.wait_error("denied")
        stop(agent)
        api.wait_error("offline")
        agent = start_agent(stack, root, agent_binary, cap=False)
        api.wait_error("permission_denied")
        stop(agent)
        api.wait_error("offline")
        print("PASS authentication, read/write policy, offline and missing capability")

        agent = start_agent(stack, root, agent_binary, management=True, logs=seeded)
        api.wait_snapshot("management authority", lambda value: value.get("management"))
        test_management(stack, root, agent_binary, api, other, network, agent, seeded, hub_process, start_hub)
        network.send(NAT_PORT, want_echo=True)
        if os.environ.get("PILOTD_PLAYWRIGHT_CORE") and os.environ.get("PILOTD_CHROMIUM"):
            subprocess.run(["node", "tests/e2e/firewall-browser.cjs", origin, str(peer.pid),
                            str(DENIED_PORT), str(NAT_PORT), str(ECHO_PORT), str(seeded).lower()],
                           check=True, timeout=95)
        else:
            print("SKIP browser (set PILOTD_PLAYWRIGHT_CORE and PILOTD_CHROMIUM)")

    for file in (root / "hub-data").iterdir():
        if file.is_file():
            contents = file.read_bytes()
            for marker in [b"ordinary-firewall-private", b"fixture-unmetered", b"fixture-drop"]:
                assert marker not in contents, f"firewall detail persisted in {file.name}"


if __name__ == "__main__":
    run(Path(sys.argv[1]), Path(sys.argv[2]))

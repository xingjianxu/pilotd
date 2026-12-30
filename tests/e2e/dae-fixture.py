"""An isolated fixture for the dae v2.1.3 native API JSON projections."""

import datetime as dt
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
import sys
import time
from urllib.parse import parse_qs, urlsplit


GROUP = "g_123456abcdef"
FIRST = "n_edcba9876543"
SECOND = "n_abcdef123456"
OUTBOUND = "Test auto outbound"
DOMAIN = "probe-private-dae.test"
PRIVATE = "raw-private-dae-fixture"
STATE = Path(sys.argv[1])
TOKEN = STATE.joinpath("etc/dae.token").read_text().strip()
STARTED = int(time.time())
ALLOWED_QUERIES = {
    "nodes": {"limit"},
    "connections": {"limit"},
    "dns/cache": {"limit"},
    "dns/log": {"limit"},
    "datapath": {"detail"},
}
REJECTED_DISCOVERY = {"foreign", "missing_discovery", "malformed_discovery", "incompatible_discovery"}
ROUTES = {
    "version", "runtime", "runtime/outbounds", "groups", "nodes", "connections",
    "dns/cache", "dns/log", "dns/rules", "datapath", "rules",
}


def timestamp(seconds):
    return dt.datetime.fromtimestamp(seconds, dt.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def outbound(name, kind, count, uploaded, downloaded):
    return {
        "name": name, "kind": kind, "active_connections": count,
        "upload_bytes": str(uploaded), "download_bytes": str(downloaded), "errors": "0",
        "total_connections": str(count),
    }


def node(identifier, name, now, latency, switched):
    return {
        "id": identifier, "name": name, "protocol": "ss", "group_ids": [GROUP],
        "subscription_tag": f"https://subscription.invalid/{PRIVATE}",
        "provider_id": "p_fixture",
        "health": [
            observation(now, "tcp", "data", "ipv4", latency),
            observation(now, "udp", "dns", "ipv6", None if switched else 29.0),
        ],
    }


def observation(now, transport, purpose, family, latency):
    return {
        "transport": transport, "purpose": purpose, "ip_version": family,
        "measurement": "http_headers" if transport == "tcp" else "dns_round_trip",
        "sample_source": "probe", "warmth": "unknown", "observed_at": now,
        "state": "healthy" if latency is not None else "unavailable",
        "latency_ms": latency, "moving_avg_ms": latency, "avg10_ms": latency,
        "error": None if latency is not None else PRIVATE,
    }


def address_answer(name, kind, data):
    return {"name": name, "type": kind, "class": "IN", "ttl": 30, "data": data}


def snapshot(route, mode):
    second = int(time.time())
    now = timestamp(second)
    uptime = second - STARTED
    started = timestamp(STARTED)
    counter = 1_000_000 + uptime * 1000
    instance = "i_fixture_one"
    generation = "gen-1"
    if mode == "restart":
        instance = "i_fixture_two"
        generation = "gen-2"
        # A lower sample from a different process and counter lifetime.
        started = timestamp(STARTED + 1)
        counter = 1_000 + uptime * 1000
    if mode == "rollback":
        # Same process and lifetime as the original samples.
        counter = 100 + uptime * 1000
    selected = SECOND if mode in {"switch", "restart"} else FIRST
    if route == "version":
        return {"api": {"name": "dae-native", "major": 2 if mode == "future" else 1,
                        "status": "stable"},
                "engine": {"name": "dae", "version": "v2.1.3"}}
    if route == "runtime":
        return {
            "observed_at": now, "instance_id": instance,
            "lifecycle": {"state": "running", "started_at": started, "uptime_seconds": str(uptime)},
            "generation": {"active_id": generation, "state": "active", "activated_at": started},
            "datapath": {"kind": "ebpf", "state": "active", "visibility": "partial"},
            "traffic": {
                "scope": "process", "observed_by": "userspace", "counter_since": started,
                "sampled_at": now, "connections": {"tcp": 1, "udp": 1, "total": 2},
                "bytes": {"upload": str(counter), "download": str(counter * 2)},
                "rates": {"window_seconds": 1, "upload_bytes_per_second": "1000",
                          "download_bytes_per_second": "2000"},
            },
            "process": {"pid": 1, "cpu_percent": 0.2}, "last_reload": None,
        }
    if route == "runtime/outbounds":
        return {
            "observed_at": now, "counter_since": started,
            "outbounds": [] if mode == "empty" else [
                outbound(OUTBOUND, "group", 1, counter, counter * 2),
                outbound("direct", "builtin", 0, counter * 3, counter * 4),
            ],
        }
    if route == "groups":
        if mode == "empty":
            return []
        return [{
            "id": GROUP, "name": OUTBOUND, "icon": None, "config_revision": "cfg_fixture",
            "policy": {"kind": "urltest", "native": "min_moving_avg"}, "member_count": 2,
            "selection": {"tcp_member_id": selected, "udp_member_id": SECOND},
        }]
    if route == "nodes":
        return {
            "observed_at": now, "next_cursor": None,
            "nodes": [] if mode == "empty" else [
                node(FIRST, "First fixture relay", now,
                     {"anonymous": 41.25, "protected": 39.25, "rollback": 71.0,
                      "restart": 79.0}.get(mode, 37.5), mode == "switch"),
                node(SECOND, "Second fixture relay", now, 16.25, True),
            ],
        }
    if route == "connections":
        return {
            "observed_at": now, "instance_id": instance, "visibility": "partial",
            "total_tcp": 3, "total_udp": 1, "truncated": True,
            "tcp": [{
                "id": "c_fixture", "flow_id": "f_fixture", "state": "active",
                "src": "192.0.2.10:4242", "dst": "198.51.100.20:443", "domain": DOMAIN,
                "outbound": OUTBOUND, "chain": [GROUP, FIRST], "chain_source": "evaluation",
                "observed_by": "userspace", "upload_bytes": "120", "download_bytes": "257",
                "pname": PRIVATE, "rule_id": None, "rule_expression": PRIVATE,
                "rule_source": "unknown", "started_at": now,
            }],
            "udp": [{
                "id": "c_fixture_udp", "flow_id": "f_fixture_udp", "state": "active",
                "src": "[2001:db8::10]:53000", "dst": "[2001:db8::20]:443", "domain": None,
                "outbound": OUTBOUND, "chain": [GROUP, SECOND], "chain_source": "unknown",
                "observed_by": "userspace", "upload_bytes": None, "download_bytes": None,
                "pname": None, "rule_id": None, "rule_expression": None,
                "rule_source": "unknown", "started_at": now,
            }],
        }
    if route == "dns/cache":
        return {
            "observed_at": now, "total": 2, "next_cursor": None,
            "coverage": {"positive": True, "negative": True, "persistent": False},
            "usage": {"entries": "2", "entry_capacity": "512"},
            "entries": [{
                "entry_id": "e_a", "domain": DOMAIN + ".", "type": "A", "class": "IN",
                "status": "positive", "expires_at": timestamp(second + 30),
                "answers": [address_answer(DOMAIN + ".", "A", "198.51.100.20")],
            }, {
                "entry_id": "e_txt", "domain": "txt-fixture.test.", "type": "TXT", "class": "IN",
                "status": "positive", "expires_at": timestamp(second + 30),
                "answers": [address_answer("txt-fixture.test.", "TXT", PRIVATE)],
            }],
        }
    if route == "dns/log":
        return {
            "observed_at": now, "total": 1, "next_cursor": None,
            "records": [{
                "id": "r_fixture", "observed_at": now, "src": "192.0.2.10:53503",
                "question": {"name": DOMAIN + ".", "type": "A"}, "status": "NOERROR",
                "cached": False, "upstream": "fixture-dns", "elapsed_ms": 7,
                "route": {"source": "dns.routing", "rule": None},
                "answers": [address_answer(DOMAIN + ".", "A", "198.51.100.20")],
            }],
        }
    if route == "dns/rules":
        return {
            "generation_id": generation, "response": [],
            "request": [{
                "rule_id": "dns.request:0", "kind": "rule", "index": 0,
                "expression": "qtype(A) -> fixture-dns", "action": "upstream",
                "upstream": "fixture-dns", "source": {"file": f"/etc/dae/{PRIVATE}"},
            }],
        }
    if route == "datapath":
        return {
            "observed_at": now, "kind": "ebpf", "state": "active", "visibility": "partial",
            "errors": [{"code": "partial_read", "message": PRIVATE}],
            "ebpf": {
                "backend": "real", "programs": "ready", "hooks": "ready",
                "health": "ok", "last_error": PRIVATE, "checked_at": now,
                "routing": {"state": "ready", "generation_id": generation, "epoch": "1"},
                "maps": {"state": "ready", "conn_state": {
                    "occupancy": 12, "capacity": 4096, "occupancy_known": True,
                }},
                "attachments": [{
                    "name": "wan_ingress", "kind": "interface", "interface": "eth-fixture",
                    "direction": "ingress", "state": "attached",
                }, {
                    "name": "routing-cgroup", "kind": "other", "hook": "connect4",
                    "state": "attached", "cgroup": f"/sys/fs/cgroup/{PRIVATE}",
                }],
            },
        }
    if route == "rules":
        return {
            "generation_id": generation, "fallback": {"outbound": "direct", "source": None},
            "rules": [{
                "rule_id": "traffic:0", "index": 0,
                "expression": f"ipversion(4) -> {OUTBOUND}", "outbound": OUTBOUND,
                "must": False, "kind": "rule", "source": {"file": f"/etc/dae/{PRIVATE}"},
            }, {
                "rule_id": "traffic:fallback", "index": 1, "expression": "fallback: direct",
                "outbound": "direct", "must": False, "kind": "fallback", "source": None,
            }],
        }
    raise AssertionError(route)


class Handler(BaseHTTPRequestHandler):
    def log_message(self, _format, *_args):
        # The audit contains only fixed route names and fixture states.
        pass

    def audit(self, entry):
        with STATE.joinpath("requests").open("a", encoding="utf-8") as stream:
            stream.write(entry + "\n")

    def send_body(self, status, content, headers=None):
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(content)))
        self.send_header("Connection", "close")
        for name, value in (headers or {}).items():
            self.send_header(name, value)
        self.end_headers()
        try:
            self.wfile.write(content)
        except (BrokenPipeError, ConnectionResetError):
            # The timeout and oversize tests intentionally abandon the response.
            pass

    def discover(self, mode):
        if self.headers.get("Authorization") is not None:
            self.audit("unexpected_discovery_auth")
            self.send_body(400, b"{}")
            return
        self.audit(f"{mode} discovery")
        if mode in {"missing_discovery", "closed"}:
            self.send_body(404, b"{}")
            return
        if mode == "malformed_discovery":
            self.send_body(200, b'{"name":')
            return
        discovery = {
            "name": "foreign/control" if mode == "foreign" else "daeuniverse/native",
            "api_major": 2 if mode == "incompatible_discovery" else 1,
            "auth": {"mode": "token", "setup_required": False},
        }
        if mode == "anonymous":
            discovery["base_path"] = "/api/v1"
            discovery["auth"]["anonymous_loopback"] = True
        self.send_body(200, json.dumps(discovery).encode())

    def do_GET(self):
        target = urlsplit(self.path)
        mode = STATE.joinpath("mode").read_text().strip()
        if target.path == "/api" and not (target.scheme or target.netloc or target.query):
            self.discover(mode)
            return
        route = target.path.removeprefix("/api/v1/")
        query = parse_qs(target.query, keep_blank_values=True)
        if (target.scheme or target.netloc or not target.path.startswith("/api/v1/")
                or route not in ROUTES or query.keys() - ALLOWED_QUERIES.get(route, set())):
            self.audit("unexpected_route")
            self.send_body(404, b"{}")
            return
        auth = self.headers.get("Authorization")
        if mode in REJECTED_DISCOVERY:
            self.audit("unexpected_native_request")
            self.send_body(404, b"{}")
            return
        if mode == "anonymous":
            if auth is not None:
                self.audit("unexpected_anonymous_auth")
                self.send_body(400, b"{}")
                return
        elif auth != "Bearer " + TOKEN:
            self.audit("missing_auth")
            self.send_body(401, b"{}")
            return
        self.audit(f"{mode} {route}")
        if route == "runtime":
            if mode == "redirect":
                self.send_body(302, b"{}", {"Location": "/unexpected-target"})
                return
            if mode == "oversize":
                self.send_body(200, b'{"data":"' + b"x" * (3 * 1024 * 1024) + b'"}')
                return
            if mode == "invalid":
                self.send_body(200, b"{invalid")
                return
            if mode == "slow":
                time.sleep(3)
            if mode in {"denied", "missing", "unavailable"}:
                status = {"denied": 401, "missing": 404, "unavailable": 503}[mode]
                self.send_body(status, json.dumps({"message": PRIVATE, "token": TOKEN}).encode())
                return
        if mode == "slow_outbounds" and route == "runtime/outbounds":
            time.sleep(2)
        if mode == "partial" and route in {"nodes", "dns/log", "rules"}:
            self.send_body(404, b'{"error":{"code":"capability_not_supported"}}')
            return
        self.send_body(200, json.dumps(snapshot(route, mode)).encode())

    def reject_method(self):
        self.audit("unexpected_method")
        self.send_body(405, b"{}")

    do_POST = do_PUT = do_PATCH = do_DELETE = do_HEAD = do_OPTIONS = reject_method


# Reserve the test port before the Agent starts. Until listen begins, socket
# connections fail and the operating system keeps the address assigned here.
with ThreadingHTTPServer(("127.0.0.1", 0), Handler, bind_and_activate=False) as server:
    server.server_bind()
    ready = STATE.joinpath("dae.port.new")
    ready.write_text(str(server.server_port))
    ready.rename(STATE.joinpath("dae.port"))
    while not STATE.joinpath("dae.listen").exists():
        time.sleep(.05)
    server.server_activate()
    server.serve_forever()

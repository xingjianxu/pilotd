"""Create disposable local listeners, one shared by two processes."""
import ctypes
import os
from pathlib import Path
import signal
import socket
import subprocess
import sys
import time

root = Path(sys.argv[1])
if os.getpid() != 1 or socket.if_nameindex() != [(1, "lo")]:
    raise RuntimeError("run in the isolated ports fixture only")


def bind(address, port, kind):
    sock = socket.socket(socket.AF_INET6 if ":" in address else socket.AF_INET, kind)
    sock.bind((address, port))
    if kind == socket.SOCK_STREAM:
        sock.listen()
    return sock


ctypes.CDLL(None).prctl(15, b"pd-port-fixture", 0, 0, 0)
shared = bind("127.91.82.73", 38181, socket.SOCK_STREAM)
if os.fork() == 0:
    signal.pause()
    os._exit(0)
udp = bind("0.0.0.0", 38181, socket.SOCK_DGRAM)
tcp6 = bind("::1", 38182, socket.SOCK_STREAM)
udp6 = bind("::", 38183, socket.SOCK_DGRAM)
client = bind("127.0.0.1", 38184, socket.SOCK_DGRAM)
client.connect(("127.0.0.1", 38181))
agent = subprocess.Popen([sys.argv[2], "--config", root / "etc/agent.toml"])
extra = None
while agent.poll() is None:
    if (root / "pause").exists():
        agent.send_signal(signal.SIGSTOP)
        (root / "paused").touch()
        while (root / "pause").exists():
            time.sleep(0.05)
        agent.send_signal(signal.SIGCONT)
    if (root / "extra").exists():
        if not extra:
            extra = bind("127.0.0.1", 38185, socket.SOCK_STREAM)
    elif extra:
        extra.close()
        extra = None
    time.sleep(0.05)
sys.exit(agent.returncode)

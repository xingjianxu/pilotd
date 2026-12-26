"""Start an Agent and a CPU fixture in the test's disposable PID namespace."""
import ctypes
import json
import os
from pathlib import Path
import subprocess
import sys
import time


def set_name(name: str) -> None:
    libc = ctypes.CDLL(None, use_errno=True)
    # PR_SET_NAME sets comm without including the fixture's command-line arguments.
    if libc.prctl(15, name.encode("ascii"), 0, 0, 0) != 0:
        raise OSError(ctypes.get_errno(), "could not set fixture comm")


def start_ticks(pid: int) -> str:
    # Fields after the final closing parenthesis start at field 3.
    return Path(f"/proc/{pid}/stat").read_text().rsplit(") ", 1)[1].split()[19]


def run_worker(root: Path, name: str) -> None:
    set_name(name)
    while not (root / "worker.stop").exists():
        until = time.monotonic() + 0.02
        while time.monotonic() < until:
            pass
        time.sleep(0.06)


def main() -> int:
    root_path, agent_bin, config, parent_name, worker_name, _secret = sys.argv[1:]
    root = Path(root_path)
    if os.getpid() != 1:
        raise RuntimeError("the process fixture requires a disposable PID namespace")
    set_name(parent_name)
    worker = os.fork()
    if worker == 0:
        run_worker(root, worker_name)
        os._exit(0)

    agent = subprocess.Popen([agent_bin, "--config", config])
    metadata = {
        "parent": os.getpid(),
        "worker": worker,
        "agent": agent.pid,
        "agent_start": start_ticks(agent.pid),
        "parent_start": start_ticks(os.getpid()),
        "worker_start": start_ticks(worker),
        "uid": os.getuid(),
    }
    temp = root / "fixture.tmp"
    temp.write_text(json.dumps(metadata))
    temp.replace(root / "fixture.json")
    # Reap the worker immediately if the browser test asks it to exit.
    while True:
        pid, status = os.wait()
        if pid == agent.pid:
            agent.returncode = os.waitstatus_to_exitcode(status)
            return agent.returncode


if __name__ == "__main__":
    sys.exit(main())

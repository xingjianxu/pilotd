"""Start an Agent and a CPU fixture in the test's disposable PID namespace."""
import ctypes
import json
import errno
import os
from pathlib import Path
import socket
import subprocess
import sys
from threading import Event, Thread
import time


def set_name(name: str) -> None:
    libc = ctypes.CDLL(None, use_errno=True)
    # PR_SET_NAME sets comm without including the fixture's command-line arguments.
    if libc.prctl(15, name.encode("ascii"), 0, 0, 0) != 0:
        raise OSError(ctypes.get_errno(), "could not set fixture comm")


def start_ticks(pid: int) -> str:
    # Fields after the final closing parenthesis start at field 3.
    return Path(f"/proc/{pid}/stat").read_text().rsplit(") ", 1)[1].split()[19]


def work_until_stop(root: Path) -> None:
    while not (root / "worker.stop").exists():
        until = time.monotonic() + 0.02
        while time.monotonic() < until:
            pass
        time.sleep(0.06)


def allow_observation(agent_pid: int) -> None:
    # A ptrace-scoped kernel may otherwise hide details from the same-UID Agent.
    libc = ctypes.CDLL(None, use_errno=True)
    pr_set_ptracer = 0x59616D61
    result = libc.prctl(pr_set_ptracer, agent_pid, 0, 0, 0)
    if result != 0 and ctypes.get_errno() != errno.EINVAL:
        raise OSError(ctypes.get_errno(), "could not allow the isolated Agent to observe the fixture")


def run_worker(root: Path, name: str, agent_pid: int) -> None:
    set_name(name)
    detailed = os.environ.get("PILOTD_TEST_PROCESS_DETAILS") == "1"
    controllable = os.environ.get("PILOTD_TEST_PROCESS_ACTIONS") == "1"
    if detailed or controllable:
        allow_observation(agent_pid)
    if not detailed:
        work_until_stop(root)
        return

    stop_thread = Event()
    thread = Thread(target=stop_thread.wait, daemon=True)
    thread.start()
    read_end, write_end = os.pipe()
    left, right = socket.socketpair()
    try:
        with (root / "fixture-storage").open("wb") as file:
            file.write(bytes(256 * 1024))
            file.flush()
            os.fsync(file.fileno())
            work_until_stop(root)
    finally:
        left.close()
        right.close()
        os.close(read_end)
        os.close(write_end)
        stop_thread.set()
        thread.join()


def main() -> int:
    root_path, agent_bin, config, parent_name, worker_name, _secret = sys.argv[1:]
    root = Path(root_path)
    if os.getpid() != 1:
        raise RuntimeError("the process fixture requires a disposable PID namespace")
    set_name(parent_name)
    agent = subprocess.Popen([agent_bin, "--config", config])
    worker = os.fork()
    if worker == 0:
        run_worker(root, worker_name, agent.pid)
        os._exit(0)
    metadata = {
        "parent": os.getpid(),
        "worker": worker,
        "agent": agent.pid,
        "agent_start": start_ticks(agent.pid),
        "parent_start": start_ticks(os.getpid()),
        "worker_start": start_ticks(worker),
        "uid": os.getuid(),
    }
    if os.environ.get("PILOTD_TEST_PROCESS_ACTIONS") == "1":
        spare = os.fork()
        if spare == 0:
            set_name(worker_name.replace("pd-b-", "pd-c-", 1))
            allow_observation(agent.pid)
            while True:
                time.sleep(30)
        metadata.update(spare=spare, spare_start=start_ticks(spare))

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

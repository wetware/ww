"""Place the entire qualification worker in its own bounded process group."""

import json
import os
import resource
import signal
import subprocess
import time

from diagnostics import check
from relay import memory

M = 1 << 20


def now():
    return time.monotonic_ns() / 1e6


def limits():
    for k, n in [
        (resource.RLIMIT_CORE, 0),
        (resource.RLIMIT_CPU, 120),
        (resource.RLIMIT_FSIZE, 1500 * M),
    ]:
        resource.setrlimit(k, (n, n))


def guard(folder, command, outer=180):
    folder.mkdir(mode=0o700)
    start = now()
    maxes = [0] * 4
    last = []
    reason = None
    with (folder / "guard.log").open("xb") as f:
        proc = subprocess.Popen(
            command,
            cwd=folder,
            start_new_session=True,
            preexec_fn=limits,
            stdin=subprocess.DEVNULL,
            stdout=f,
            stderr=subprocess.STDOUT,
        )
        try:
            while proc.poll() is None:
                elapsed = (now() - start) / 1000
                pidfile = folder / "session/pids"
                nums = pidfile.read_text().split() if pidfile.exists() else []
                if len(nums) == 3:
                    last = list(map(int, nums))
                values = [memory(pid) if pid else 0 for pid in [proc.pid, *last]]
                vals = [x if type(x) == int else 0 for x in values]
                for i, n in enumerate(vals):
                    maxes[i] = max(maxes[i], n)
                if elapsed >= outer:
                    reason = "wall"
                if (not last or not all(last)) and elapsed > 30:
                    reason = "staging deadline"
                if (
                    any(v > m * M for v, m in zip(vals, [256, 7168, 256, 1024]))
                    or sum(vals) > 8192 * M
                ):
                    reason = "physical memory"
                if reason:
                    break
                time.sleep(0.01)
        finally:
            if proc.poll() is None:
                os.killpg(proc.pid, signal.SIGTERM)
                try:
                    proc.wait(20)
                except subprocess.TimeoutExpired:
                    os.killpg(proc.pid, signal.SIGKILL)
                    proc.wait(3)
    record = dict(
        worker_exit=proc.returncode,
        deadline_s=outer,
        elapsed_ms=now() - start,
        stop_reason=reason,
        observed_peaks_worker_helper_launcher_host=maxes,
        pids=last,
    )
    (folder / "guard.json").write_text(json.dumps(record, indent=2) + "\n")
    print(record, flush=True)
    check(
        not reason and proc.returncode == 0 and len(last) == 3 and all(maxes),
        "quarantine " + str(folder),
    )

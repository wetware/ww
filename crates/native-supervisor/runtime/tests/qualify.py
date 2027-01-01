"""Run one prepared workload on disposable Linux, or check a saved run."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile
import time

ROOT = Path(__file__).resolve().parent
# Each tuple pins the original store.tar and its external identity descriptor.
IMAGES = {
    "alpine": (
        "c2fd2d92094a5bae298f9420c88b873a9318064faaa58948b1fa7517d703bc1c",
        "501a14a2e3c417b8f788937e13a05a04f0471f6d00418f08cb18a7bf47a81558",
    ),
    "rust-bookworm": (
        "c29b7534f21b6e2e62768812d9c29c2570165b48ff453225611ddfb3f857aba9",
        "ae4df2180e91d3b7c9f1b7a011648bd74d689c6e304f666204f68cf9969bc0e1",
    ),
}
JOB = "1229e9859c2385f77268c7bb4fa578defff0935264dde1eacd2e77d4e471b61a"
COLD = "0c67130c26d1aa056a7575be2265c7597849543fbaa17e3d0545846fe00ac608"
EDITED = "8cf3203dea3b9cf2327e01d823563fb5aa88ed1375336902cda46d62d8b09218"


def require(ok, message):
    if not ok:
        raise RuntimeError(message)


def verify(path, pin):
    require(path.is_file() and not path.is_symlink(), str(path))
    with path.open("rb") as f:
        actual = hashlib.file_digest(f, "sha256").hexdigest()
    require(actual == pin, "pin mismatch " + str(path))


def inputs(case, stores):
    image = "rust-bookworm" if case == "authority" else case
    store = stores / image
    pin, identity = IMAGES[image]
    desc = store / "descriptor.json"
    verify(desc, identity)
    verify(store / "store.tar", pin)
    if case != "authority":
        return pin, desc, ROOT / (image + ".sh"), store, [], 1536 << 20

    job = stores / "authority" / "job.json"
    verify(job, JOB)
    plan = json.loads(job.read_bytes())
    for name, spec in plan["files"].items():
        verify(job.parent / name, spec["sha256"])
    require(plan["image"]["store_sha256"] == pin, "wrong job image")
    return pin, desc, job.parent / "entry.sh", store, [job.parent / "context.tar"], 2304 << 20


def check_result(case, result):
    events = (result / "events").read_text().splitlines()
    require(events == ["READY", "EXIT 0"], "failed workload")
    record = json.loads((result / "termination.json").read_bytes())
    require(record.get("cleanup_verified") is True, "cleanup unverified")
    trace = record["trace"]
    require(trace["exit"]["raw"] == 0 and not trace["kill_count"], "termination")
    require(record["before_delete"]["peak"] > 0, "missing memory peak")
    output = (result / "output").read_text()
    if case == "authority":
        tests = re.findall(r"test result: ok. (\d+) passed; 0 failed", output)
        require(tests == ["65", "65", "66"] and "AUTHORITY PASS" in output, "tests")
        phases = re.findall(r"^(\w+) build_ns=\d+ pid=1 compiled=(\d+)", output, re.M)
        require(phases == [("cold", "166"), ("unchanged", "0"), ("incremental", "1")], "builds")
        hashes = re.findall(r"^([a-f0-9]{64})  ../target/debug/deps/authority-", output, re.M)
        require(hashes == [COLD, COLD, EDITED], "authority executable mismatch")
    else:
        owners = {
            "alpine": ["0:42:640 /etc/shadow"],
            "rust-bookworm": [
                "0:42:640 /etc/shadow",
                "0:0:4755 /usr/bin/passwd",
                "0:101:2755 /usr/bin/ssh-agent",
                "42:0:700 /var/cache/apt/archives/partial",
                "0:4:640 /var/log/apt/term.log",
                "0:43:660 /var/log/btmp",
                "0:8:2775 /var/mail",
                "0:50:2775 /usr/local/share/fonts",
            ],
        }[case]
        lines = output.splitlines()
        for owner in owners:
            require(owner in lines, "ownership " + owner)
        if case == "rust-bookworm":
            require(
                "clone3 ENOSYS, clone(CLONE_NEWUSER) EPERM" in lines,
                "namespace policy",
            )
            values = re.findall(r"^value=(\d+)$", output, re.M)
            require(values == ["42", "42", "43"], "offline Cargo values")
            for name in ("src/lib.rs", "Cargo.lock", "probe.rlib"):
                a, b, c = re.findall(r"^([0-9a-f]{64})  " + re.escape(name) + "$", output, re.M)
                require(a == b and (b == c) == (name == "Cargo.lock"), name)
    print(case, record["instance"], record["before_delete"])


def monitor(proc, state, cg, memory):
    expiry = time.monotonic() + 180
    owners, live, groups = set(), set(), set()
    mounted = False
    while proc.poll() is None:
        require(time.monotonic() < expiry, 'outer timeout')
        for base in (state / 'overlays').glob('wwc-*-*'):
            pid = int(base.name.split('-')[1])
            sup = Path('/proc') / str(pid)
            group = cg / base.name
            try:
                if pid not in owners:
                    print('supervisor', pid, 'uid_map', (sup/'uid_map').read_text().split(),
                          'gid_map', (sup/'gid_map').read_text().split(), flush=True)
                    owners.add(pid)
                if not mounted and str(base/'merged') in (sup/'mountinfo').read_text():
                    print('mount observed', base/'merged', flush=True)
                    mounted = True
                pids = set(map(int, (group/'cgroup.procs').read_text().split()))
                live.update(pids)
                if pids and group not in groups:
                    expected = {'pids.max':'128', 'cpu.max':'180000 100000',
                                'memory.max':str(memory), 'memory.swap.max':'0'}
                    limits = {f:(group/f).read_text().strip() for f in expected}
                    print('live', group, pids, limits, flush=True)
                    require(limits == expected, 'controller mismatch')
                    groups.add(group)
            except (FileNotFoundError, ProcessLookupError):
                pass
        time.sleep(.005)
    print('observed', len(live), 'PIDs and', len(groups), 'groups, mount', mounted)
    require(proc.returncode == 0, 'client failure')
    require(live and owners and len(groups) == 1 and mounted, 'incomplete observations')
    require(not any(g.exists() for g in groups), 'group remains')
    require(not any(Path('/proc',str(p)).exists() for p in live | owners), 'PID remains')
    state.rmdir()
    print('observed PIDs, cgroup and state absent')


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("case", choices=[*IMAGES, "authority"])
    parser.add_argument("stores", type=Path)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--verify-only", action="store_true")
    mode.add_argument("--result", type=Path)
    mode.add_argument("--bundle", type=Path)
    a = parser.parse_args()
    pin, desc, script, store, extra, memory = inputs(a.case, a.stores.resolve())
    if a.verify_only:
        return
    if a.result:
        check_result(a.case, a.result)
        return
    bundle = a.bundle.resolve()
    pins = dict(line.split()[::-1] for line in (bundle / "BIN.sha256").read_text().splitlines())
    for name in ("ww-native-supervisor", "native-cell", "qualification"):
        verify(bundle / name, pins[name])
    path = os.environ["DELEGATION"]
    result = Path(tempfile.mkdtemp(prefix=a.case + "-", dir=Path.cwd())).resolve()
    state = result / "state"
    state.mkdir(mode=0o700)
    print("run directory", result, flush=True)
    args = [
        bundle / "qualification", pin, desc, pins["native-cell"], script,
        bundle / "ww-native-supervisor", bundle / "native-cell", store, state, path, *extra,
    ]
    with (result / "events").open("wb") as ev, (result / "output").open("wb") as output:
        proc = subprocess.Popen(args, cwd=result, stdin=subprocess.PIPE, stdout=ev, stderr=output)
        try:
            proc.stdin.write(b"GO\n")
            proc.stdin.close()
            monitor(proc, state, Path("/sys/fs/cgroup" + path), memory)
        except BaseException:
            if proc.poll() is None:
                proc.terminate()
                proc.wait(timeout=15)
            raise
    check_result(a.case, result)


if __name__ == "__main__":
    main()

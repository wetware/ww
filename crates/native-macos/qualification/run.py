"""Run one guarded, trusted qualification transaction. No discovery or fallback."""

import argparse
import asyncio
import hashlib
import json
import os
import plistlib
import resource
import shutil
import stat
import subprocess
import sys
from pathlib import Path

import relay
from diagnostics import check, unique
from guard import M, guard, now

CASES = """exit wrong-user wrong-args wrong-image withheld kill release timeout
clean-refusal streams caller-gone forced-io isolation-a isolation-b cargo authority""".split()
RUST = {"cargo", "authority"}


def digest(path):
    check(stat.S_ISREG(path.lstat().st_mode), path)
    with path.open("rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()


def stage(src, dest, length, pin):
    check(src.lstat().st_size == length and stat.S_ISREG(src.lstat().st_mode), src)
    start = now()
    with src.open("rb") as r, dest.open("xb") as w:
        left = length
        while left:
            buf = r.read(min(left, 4 * M))
            check(buf, "short source")
            w.write(buf)
            left -= len(buf)
        check(not r.read(1), "overlong source")
        w.flush()
        copied = now()
        os.fsync(w.fileno())
        synced = now()
    dest.chmod(0o400)
    check(digest(dest) == pin, "staged digest")
    return dict(
        copy_ms=copied - start,
        fsync_ms=synced - copied,
        sha256_ms=now() - synced,
        stage_ms=now() - start,
        length=length,
        store=str(dest),
    )


def authority(src, dest, pins):
    start = now()
    dest.mkdir(mode=0o700)
    receipt = src / "SHA256SUMS"
    check(receipt.stat().st_size <= 8192, "manifest size")
    stage(receipt, dest / "SHA256SUMS", receipt.stat().st_size, pins["bundle"])
    files = set()
    total = 0
    for line in (dest / "SHA256SUMS").read_text().splitlines():
        pin, name = line.split("  ", 1)
        rel = Path(name)
        check(
            not rel.is_absolute() and ".." not in rel.parts and rel not in files,
            "manifest path",
        )
        files.add(rel)
        size = (src / rel).lstat().st_size
        total += size
        check(total <= 140 * M and len(files) <= 45, "fixture budget")
        (dest / rel).parent.mkdir(parents=True, exist_ok=True)
        stage(src / rel, dest / rel, size, pin)
    check(
        len(files) == 45 and digest(dest / "job.json") == pins["job"],
        "authority inventory",
    )
    check(digest(dest / "context.tar") == pins["context"], "context")
    return dict(
        fixture_ms=now() - start,
        total=total,
        job=pins["job"],
        plan=json.loads((dest / "job.json").read_bytes()),
    )


def verify_boot(boot, pins):
    for name in ("kernel", "initramfs", "vzlauncher"):
        check(digest(boot / name) == pins[name], name)
    check(boot.resolve() == boot, "noncanonical boot directory")
    for item, key in [
        ("init", "init"),
        ("bin/ww-native-supervisor", "supervisor"),
        ("bin/native-cell", "adapter"),
    ]:
        data = subprocess.check_output(
            ["/usr/bin/tar", "-xOf", boot / "initramfs", item]
        )
        check(hashlib.sha256(data).hexdigest() == pins[key], item)
        if key == "init":
            check(
                pins["store"].encode() in data and b"--store-sha256" in data,
                "archive pin",
            )
            check(
                b"ww-observe" in data and (b"ww-fds" in data) == pins["fds"], "observer"
            )
    launcher = boot / "vzlauncher"
    subprocess.run(["/usr/bin/codesign", "--verify", "--strict", launcher], check=True)
    entitlements = plistlib.loads(
        subprocess.check_output(
            ["/usr/bin/codesign", "-d", "--entitlements", "-", "--xml", launcher]
        )
    )
    check(
        entitlements == {"com.apple.security.virtualization": True},
        "unexpected entitlements",
    )
    doctor = json.loads(subprocess.check_output([launcher, "--doctor"], timeout=3))
    check(doctor["event"] == "supported", "virtualization unavailable")


def worker(args):
    check(
        resource.getrlimit(resource.RLIMIT_CPU)[1] == 120
        and os.getsid(0) == os.getpid(),
        "outer guard required",
    )
    check(
        not any(k.startswith("WW_TEST_NATIVE_") for k in os.environ),
        "ambient test settings",
    )
    raw = args.pins.read_bytes()
    check(hashlib.sha256(raw).hexdigest() == args.sha256, "unapproved profile")
    pins = json.loads(raw, object_pairs_hook=unique)
    case = args.case
    image = "rust-bookworm" if case in RUST else "alpine"
    check(
        pins["image"] == image
        and pins["fds"] == (case in ("caller-gone", "forced-io")),
        "profile",
    )
    check(digest(args.host) == pins["host"], "Host binary")
    verify_boot(args.boot, pins)
    root = Path.cwd()
    check(shutil.disk_usage(root).free > 4096 * M, "staging headroom")
    (root / "store").mkdir(mode=0o700)
    store = root / "store/store.tar"
    length = 1476502528 if case in RUST else 8824832
    meta = stage(args.oci / image / "store.tar", store, length, pins["store"])
    env = dict(
        WW_TEST_NATIVE_SUPERVISOR_SHA256=pins["supervisor"],
        WW_TEST_NATIVE_ADAPTER_SHA256=pins["adapter"],
        WW_TEST_NATIVE_CASE=case,
        WW_TEST_NATIVE_STORE_TAR=str(store),
    )
    if case == "authority":
        dest = root / "authority"
        meta["bundle"] = authority(args.oci / "authority", dest, pins)
        env["WW_TEST_NATIVE_AUTHORITY"] = str(dest)
        start = now()
        subprocess.run(
            [sys.executable, "-I", "-B", dest / "verify.py", dest, pins["job"], store],
            check=True,
            timeout=12,
        )
        meta["fixture_verify_ms"] = now() - start
    meta.update(
        case=case,
        image=image,
        profile=pins,
        supervisor=pins["supervisor"],
        boot_sha256=pins["initramfs"],
    )
    (root / "staging.json").write_text(json.dumps(meta, indent=2) + "\n")
    resource.setrlimit(resource.RLIMIT_FSIZE, (16 * M, 16 * M))
    cmd = [
        args.boot / "vzlauncher",
        "--kernel",
        args.boot / "kernel",
        "--initrd",
        args.boot / "initramfs",
        "--store",
        store.parent,
        "--image",
        pins["reference"],
        "--state",
        args.state,
        "--domain",
        pins["domain"],
        "--memory-mib",
        "6144",
        "--cpus",
        "2",
        "--idle-ms",
        "30000",
    ]
    driver = [args.host, "native_cell_linux_supervisor", "--ignored", "--nocapture"]
    result = asyncio.run(
        relay.run(cmd, driver, env, root / "session", observe_helpers=relay.helpers)
    )
    check(result["qualified"], result["faults"])
    check(digest(store) == pins["store"], "changed archive")


if __name__ == "__main__":
    os.umask(0o077)
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("case", choices=CASES)
    parser.add_argument("sha256", help="approved SHA-256 of private test profile")
    for name in ["pins", "host", "boot", "oci", "state", "out"]:
        parser.add_argument(name, type=Path)
    parser.add_argument("--worker", action="store_true", help=argparse.SUPPRESS)
    args = parser.parse_args()
    check(
        all(p.is_absolute() for p in vars(args).values() if isinstance(p, Path)),
        "absolute paths required",
    )
    if args.worker:
        worker(args)
    else:
        guard(
            args.out,
            [sys.executable, "-B", Path(__file__).resolve(), *sys.argv[1:], "--worker"],
        )
        from audit import audit

        audit(args.out)

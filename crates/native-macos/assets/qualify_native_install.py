"""Disposable signed-release installation to installed-FHS profile doctor fixture.

Never uses a distribution key. Verifies an opted-in native release installs
0600 native files, the installed Host materializes its private cache from
$HOME/.ww/fhs with no separate asset staging, offline reuse works after the
native FHS copy is withheld, and a corrupt cache entry fails closed.
"""

import argparse
import hashlib
import json
import os
import secrets
import shutil
import stat
import subprocess
from pathlib import Path

from qualify_install import install, require, sha


def run(host, home, env, args, timeout=60):
    result = subprocess.run(
        [str(host), *args],
        cwd=home,
        env=env,
        capture_output=True,
        timeout=timeout,
        text=True,
    )
    return result


def parse_inventory(path):
    lines = path.read_text().splitlines()
    require(lines[0] == "ww-native-v1 native/macos-arm64", "inventory header")
    header = {}
    for line in lines[1:4]:
        key, value = line.split()
        header[key] = value
    pins = {}
    for line in lines[4:]:
        name, size, pin = line.split()
        pins[name] = (int(size), pin)
    return header, pins


def qualify(host, digest, baseline, native_fhs, store_tar, descriptor, destination):
    destination = destination.resolve()
    install(host, digest, baseline, destination, native_fhs)
    home = destination / "home"
    fhs = home / ".ww/fhs"
    native = fhs / "native"
    require(native.is_dir(), "native subset not installed in FHS")
    for path in native.rglob("*"):
        if path.is_file():
            require(stat.S_IMODE(path.stat().st_mode) == 0o600, path)
    inventory = native / "macos-arm64/inventory"
    require(inventory.is_file(), "installed inventory")
    header, pins = parse_inventory(inventory)
    archive = sha(store_tar)
    require(header["store"] == archive, "installed archive pin")
    inventory_sha = sha(inventory)
    meta = json.loads(descriptor.read_bytes())
    for field in ("reference", "manifest_digest", "config_digest"):
        require(isinstance(meta.get(field), str) and meta[field], field)

    native_root = home / ".ww/native"
    for name in ("state", "cache", "store"):
        (native_root / name).mkdir(mode=0o700, parents=True, exist_ok=True)
    store = native_root / "store/store.tar"
    shutil.copyfile(store_tar, store)
    store.chmod(0o400)
    require(sha(store) == archive, "staged store hash")
    profile = native_root / "profile.json"
    profile.write_text(
        json.dumps(
            {
                "route": "runtime",
                "reference": meta["reference"],
                "manifest_digest": meta["manifest_digest"],
                "config_digest": meta["config_digest"],
                "limits": {
                    "memory_bytes": 67108864,
                    "pids_max": 16,
                    "cpu_quota_micros": 50000,
                    "cpu_period_micros": 100000,
                    "nofile": 128,
                    "wall_millis": 10000,
                },
                "state": str(native_root / "state"),
                "store": str(native_root / "store"),
                "cache": str(native_root / "cache"),
                "fhs": str(fhs),
                "supervisor_sha256": header["supervisor"],
                "adapter_sha256": header["adapter"],
                "archive_sha256": archive,
                "inventory_sha256": inventory_sha,
                "argv": ["/bin/sh", "-ec", "exit 0"],
                "domain": secrets.token_hex(32),
            },
            indent=2,
        )
        + "\n"
    )
    profile.chmod(0o600)
    installed_host = home / ".ww/bin/ww"
    require(sha(installed_host) == digest, "installed Host")
    env = {
        "HOME": str(home),
        "WW_CONFIGURE_PATH": "0",
        "RAYON_NUM_THREADS": "2",
        "PATH": "/usr/bin:/bin",
        "CI": "1",
    }
    first = run(
        installed_host,
        home,
        env,
        ["doctor", "--native-profile", str(profile)],
    )
    require(
        first.returncode == 0 and "Native inputs verified" in first.stdout,
        "doctor first run: " + first.stderr + first.stdout,
    )
    cache = native_root / "cache" / ("native-" + inventory_sha)
    launcher = cache / "vzlauncher"
    require(launcher.is_file(), "materialized launcher")
    inode = launcher.stat().st_ino
    modes = {}
    for name, mode in [
        ("vzlauncher", 0o500),
        ("kernel", 0o400),
        ("initramfs", 0o400),
        ("inventory", 0o400),
    ]:
        path = cache / name
        modes[name] = stat.S_IMODE(path.stat().st_mode)
        require(modes[name] == mode, f"cache mode {name}: {modes[name]:o}")
    require(sha(cache / "inventory") == inventory_sha, "cached inventory hash")
    for name in ("vzlauncher", "kernel", "initramfs"):
        size, pin = pins[name]
        require(
            (cache / name).stat().st_size == size and sha(cache / name) == pin,
            f"cached {name} pin",
        )

    # The installed FHS copy is not needed after cache publication.
    withheld = home / ".ww/fhs-native-withheld"
    native.rename(withheld)
    second = run(
        installed_host,
        home,
        env,
        ["doctor", "--native-profile", str(profile)],
    )
    require(
        second.returncode == 0
        and "Native inputs verified" in second.stdout
        and launcher.stat().st_ino == inode,
        "doctor offline reuse: " + second.stderr + second.stdout,
    )

    # A corrupt published cache entry fails closed.
    kernel = cache / "kernel"
    kernel.chmod(0o600)
    kernel.write_bytes(b"tampered")
    kernel.chmod(0o400)
    corrupt = run(
        installed_host,
        home,
        env,
        ["doctor", "--native-profile", str(profile)],
    )
    require(corrupt.returncode != 0, "corrupt cache accepted")
    result = {
        "installed_host_sha256": digest,
        "inventory_sha256": inventory_sha,
        "archive_sha256": archive,
        "supervisor_sha256": header["supervisor"],
        "adapter_sha256": header["adapter"],
        "cache_directory": cache.name,
        "cache_modes": modes,
        "offline_reuse_inode": inode,
        "offline_reuse": True,
        "corrupt_cache_exit": corrupt.returncode,
        "withheld_native": withheld.name,
    }
    (destination / "native-install-result.json").write_text(
        json.dumps(result, indent=2) + "\n"
    )
    print(json.dumps(result, indent=2))


if __name__ == "__main__":
    os.umask(0o077)
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("host", type=Path)
    parser.add_argument("host_sha256")
    parser.add_argument("baseline", type=Path)
    parser.add_argument("native_fhs", type=Path)
    parser.add_argument("store_tar", type=Path)
    parser.add_argument("descriptor", type=Path)
    parser.add_argument("destination", type=Path)
    args = parser.parse_args()
    require(not args.destination.exists(), "destination must be absent")
    qualify(
        args.host.resolve(),
        args.host_sha256,
        args.baseline.resolve(),
        args.native_fhs.resolve(),
        args.store_tar.resolve(),
        args.descriptor.resolve(),
        args.destination,
    )

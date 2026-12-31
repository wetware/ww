#!/usr/bin/env python3
"""Build a Linux ARM64 initramfs from exactly two operator-pinned executables."""

import argparse
import gzip
import hashlib
import io
import json
import os
import re
import stat
import struct
import subprocess
from pathlib import Path


def digest(data):
    return hashlib.sha256(data).hexdigest()


def read_elf(path, expected=None):
    data = path.read_bytes()
    if expected is not None and digest(data) != expected:
        raise ValueError(f"{path}: digest mismatch")
    if len(data) < 64 or data[:6] != b"\x7fELF\x02\x01" or data[18:20] != b"\xb7\x00":
        raise ValueError(f"{path}: expected little-endian AArch64 ELF64")
    # No dynamic loader is present after switch_root.
    start = struct.unpack_from("<Q", data, 32)[0]
    size, count = struct.unpack_from("<HH", data, 54)
    if size != 56 or not count or start + count * size > len(data):
        raise ValueError(f"{path}: invalid ELF program headers")
    types = {struct.unpack_from("<I", data, start + i * size)[0] for i in range(count)}
    if 1 not in types or 3 in types:
        raise ValueError(f"{path}: expected a static executable")
    return data


def store_pin(value):
    if not re.fullmatch("[0-9a-f]{64}", value):
        raise argparse.ArgumentTypeError("expected lowercase store SHA-256")
    return value


def archive(init, supervisor, cell):
    # Linux newc. Fix ordering, modes, inode numbers, timestamps and uid/gid.
    result = bytearray()

    def pad():
        result.extend(bytes(-len(result) % 4))

    executable = stat.S_IFREG | 0o755
    entries = [
        ("dev", stat.S_IFDIR | 0o755, b""),
        ("dev/console", stat.S_IFCHR | 0o600, b""),
        ("init", executable, init),
        ("bin", stat.S_IFDIR | 0o755, b""),
        ("bin/ww-native-supervisor", executable, supervisor),
        ("bin/native-cell", executable, cell),
        ("TRAILER!!!", 0, b""),
    ]
    for ino, (name, mode, data) in enumerate(entries, 1):
        links = 2 if stat.S_ISDIR(mode) else 1
        major, minor = (5, 1) if name == "dev/console" else (0, 0)
        fields = (
            ino,
            mode,
            0,
            0,
            links,
            0,
            len(data),
            0,
            0,
            major,
            minor,
            len(name) + 1,
            0,
        )
        result.extend(b"070701")
        result.extend(b"".join(b"%08x" % value for value in fields))
        result.extend(name.encode("ascii") + b"\0")
        pad()
        result.extend(data)
        pad()
    return bytes(result)


def compress(data):
    result = io.BytesIO()
    with gzip.GzipFile(fileobj=result, mode="wb", mtime=0, compresslevel=9) as gz:
        gz.write(data)
    return result.getvalue()


def build_environment(store_sha256, environ=None):
    environment = dict(os.environ if environ is None else environ)
    environment.update(
        STORE_PIN=store_sha256,
        SOURCE_DATE_EPOCH="0",
        LC_ALL="C",
        TZ="UTC",
        CARGO_INCREMENTAL="0",
    )
    for key in (
        "RUSTFLAGS",
        "CARGO_ENCODED_RUSTFLAGS",
        "CARGO_BUILD_RUSTFLAGS",
        "CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_RUSTFLAGS",
        "RUSTC",
        "RUSTC_WRAPPER",
        "RUSTC_WORKSPACE_WRAPPER",
        "CARGO_BUILD_RUSTC",
    ):
        environment.pop(key, None)
    for key in list(environment):
        if key.startswith("CARGO_PROFILE_RELEASE_"):
            environment.pop(key)
    return environment


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--supervisor", type=Path, required=True)
    parser.add_argument("--supervisor-sha256", required=True)
    parser.add_argument("--cell", type=Path, required=True)
    parser.add_argument("--cell-sha256", required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--store-sha256", type=store_pin, required=True)
    parser.add_argument(
        "--observe-fds", action="store_true", help="include socket census"
    )
    parser.add_argument("--observe", action="store_true", help="qualification only")
    args = parser.parse_args()
    supervisor = read_elf(args.supervisor, args.supervisor_sha256)
    cell = read_elf(args.cell, args.cell_sha256)
    target = "aarch64-unknown-linux-musl"
    out = args.out.resolve()
    target_dir = out / "target"
    observe = args.observe or args.observe_fds
    features = (
        ["--features", "observe-fds" if args.observe_fds else "observe"]
        if observe
        else []
    )
    subprocess.run(
        [
            "cargo",
            "rustc",
            "--locked",
            "--release",
            "--target",
            target,
            "--target-dir",
            target_dir,
            *features,
            "--",
            "-C",
            "linker-flavor=ld.lld",
            "-C",
            "linker=rust-lld",
        ],
        env=build_environment(args.store_sha256),
        cwd=Path(__file__).resolve().parent,
        check=True,
    )
    init = read_elf(target_dir / target / "release" / "ww-native-init")
    if args.store_sha256.encode() not in init:
        raise ValueError("stage zero missing the store pin")
    raw = archive(init, supervisor, cell)
    packed = compress(raw)
    metadata = {
        "observer": observe,
        "observe_fds": args.observe_fds,
        "store_sha256": args.store_sha256,
        "init_sha256": digest(init),
        "supervisor_sha256": digest(supervisor),
        "cell_sha256": digest(cell),
        "compressed_sha256": digest(packed),
        "compressed_size": len(packed),
        "uncompressed_sha256": digest(raw),
        "uncompressed_size": len(raw),
    }
    (out / "initramfs.cpio").write_bytes(raw)
    (out / "initramfs.cpio.gz").write_bytes(packed)
    (out / "initramfs.json").write_text(json.dumps(metadata, indent=2) + "\n")


if __name__ == "__main__":
    main()

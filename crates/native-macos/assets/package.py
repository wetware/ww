"""Build the native subset of a release FHS. Never signs a release."""

import argparse
import gzip
import hashlib
import json
import os
import plistlib
import struct
import subprocess
from pathlib import Path


def digest(data):
    return hashlib.sha256(data).hexdigest()


def read(path):
    if not 0 < path.stat().st_size <= 64 << 20:
        raise ValueError(f"invalid input size for {path}")
    return path.read_bytes()


def record(name, data):
    return f"{name} {len(data)} {digest(data)}\n"


LAYOUT = (
    ("dev", 0o40755, 2, 0, 0),
    ("dev/console", 0o20600, 1, 5, 1),
    ("init", 0o100755, 1, 0, 0),
    ("bin", 0o40755, 2, 0, 0),
    ("bin/ww-native-supervisor", 0o100755, 1, 0, 0),
    ("bin/native-cell", 0o100755, 1, 0, 0),
    ("TRAILER!!!", 0, 1, 0, 0),
)


def verify_guest(raw, meta):
    if not isinstance(meta, dict):
        raise ValueError("invalid guest build receipt")
    if (
        type(meta.get("observer")) is not bool
        or type(meta.get("observe_fds")) is not bool
        or meta["observer"]
        or meta["observe_fds"]
    ):
        raise ValueError("instrumented guest image cannot be packaged")
    pins = {}
    for key in ("init", "supervisor", "cell", "store"):
        pin = meta.get(key + "_sha256")
        if (
            not isinstance(pin, str)
            or len(pin) != 64
            or bytes.fromhex(pin).hex() != pin
        ):
            raise ValueError("invalid guest receipt pin")
        pins[key] = pin
    if (
        digest(raw) != meta.get("uncompressed_sha256")
        or len(raw) != meta.get("uncompressed_size")
    ):
        raise ValueError("wrong guest build receipt")
    offset = 0
    members = {}
    for index, (name, mode, links, major, minor) in enumerate(LAYOUT, 1):
        header = raw[offset : offset + 110]
        if len(header) != 110 or header[:6] != b"070701":
            raise ValueError("unsupported guest archive")
        try:
            fields = [int(header[i : i + 8], 16) for i in range(6, 110, 8)]
        except ValueError as error:
            raise ValueError("invalid guest archive header") from error
        if (
            fields[0] != index
            or fields[1] != mode
            or fields[2] != 0
            or fields[3] != 0
            or fields[4] != links
            or fields[5] != 0
            or fields[7] != 0
            or fields[8] != 0
            or fields[9] != major
            or fields[10] != minor
            or fields[12] != 0
        ):
            raise ValueError("unexpected guest member metadata")
        name_end = offset + 110 + len(name) + 1
        if (
            fields[11] != len(name) + 1
            or raw[offset + 110 : name_end] != name.encode("ascii") + b"\0"
        ):
            raise ValueError("unexpected guest member")
        start = (name_end + 3) & ~3
        if any(raw[name_end:start]):
            raise ValueError("invalid guest archive padding")
        end = start + fields[6]
        if end > len(raw):
            raise ValueError("truncated guest archive")
        padded = (end + 3) & ~3
        if any(raw[end:padded]):
            raise ValueError("invalid guest archive padding")
        members[name] = raw[start:end]
        offset = padded
    if offset != len(raw):
        raise ValueError("trailing guest archive")
    for key, name in (
        ("init", "init"),
        ("supervisor", "bin/ww-native-supervisor"),
        ("cell", "bin/native-cell"),
    ):
        if digest(members[name]) != pins[key]:
            raise ValueError(f"guest {key} does not match build receipt")
    init = members["init"]
    if pins["store"].encode() not in init or b"--store-sha256" not in init:
        raise ValueError("stage zero store mismatch")
    return pins


def compressed(folder, name, data):
    # Match the guest recipe, including a zero timestamp and no filename.
    output = folder / (name + ".gz")
    with output.open("xb") as dst, gzip.GzipFile(
        filename="", fileobj=dst, mode="wb", mtime=0, compresslevel=9
    ) as stream:
        stream.write(data)
    return record(name, data) + record(output.name, read(output))


def package(launcher, kernel, initramfs, output):
    launcher_data = read(launcher)
    kernel_data = read(kernel)
    raw = read(initramfs)
    meta = json.loads(initramfs.with_name("initramfs.json").read_bytes())
    pins = verify_guest(raw, meta)
    mac = output / "fhs/native/macos-arm64"
    linux = output / "fhs/native/linux-arm64"
    output.mkdir(mode=0o700)
    mac.mkdir(parents=True)
    linux.mkdir()
    target = mac / "vzlauncher"
    target.write_bytes(launcher_data)
    subprocess.run(["/usr/bin/codesign", "--verify", "--strict", target], check=True)
    entitlements = subprocess.check_output(
        ["/usr/bin/codesign", "-d", "--entitlements", "-", "--xml", target]
    )
    if plistlib.loads(entitlements) != {"com.apple.security.virtualization": True}:
        raise ValueError("unexpected launcher entitlements")
    header = "ww-native-v1 native/macos-arm64\n"
    for field in ("supervisor", "cell", "store"):
        key = "adapter" if field == "cell" else field
        header += f"{key} {pins[field]}\n"
    receipt = record(target.name, launcher_data)
    receipt += compressed(linux, "kernel", kernel_data)
    receipt += compressed(linux, "initramfs", raw)
    # Retain the five-line receipt for the original offline staging example.
    (output / "inventory").write_text(receipt)
    return publish(mac, header + receipt)


def publish(folder, receipt):
    raw = receipt.encode("ascii")
    (folder / "inventory").write_bytes(raw)
    print(f"{digest(raw)}  fhs/native/{folder.name}/inventory")


def static_arm64_elf(data, label):
    if len(data) < 64 or data[:6] != b"\x7fELF\x02\x01" or data[18:20] != b"\xb7\x00":
        raise ValueError(f"{label}: expected little-endian Linux ARM64 ELF64")
    start = struct.unpack_from("<Q", data, 32)[0]
    size, count = struct.unpack_from("<HH", data, 54)
    if size != 56 or not count or start + count * size > len(data):
        raise ValueError(f"{label}: invalid ELF program headers")
    types = {struct.unpack_from("<I", data, start + i * size)[0] for i in range(count)}
    if 1 not in types or 3 in types:
        raise ValueError(f"{label}: expected a static executable")
    return data


def linux_pair(supervisor, adapter, output):
    pairs = []
    for name, source in [("ww-native-supervisor", supervisor), ("native-cell", adapter)]:
        data = read(source)
        static_arm64_elf(data, str(source))
        pairs.append((name, data))
    folder = output / "fhs/native/linux-arm64"
    output.mkdir(mode=0o700)
    folder.mkdir(parents=True)
    receipt = "ww-native-v1 native/linux-arm64\n"
    for name, data in pairs:
        receipt += compressed(folder, name, data)
    publish(folder, receipt)


if __name__ == "__main__":
    os.umask(0o077)
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--linux", action="store_true", help="supervisor adapter output")
    parser.add_argument("inputs", nargs="+", type=Path)
    args = parser.parse_args()
    if args.linux and len(args.inputs) == 3:
        linux_pair(*args.inputs)
    elif not args.linux and len(args.inputs) == 4:
        package(*args.inputs)
    else:
        parser.error("expected launcher kernel initramfs output or --linux supervisor adapter output")

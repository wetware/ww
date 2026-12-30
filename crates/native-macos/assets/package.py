"""Build the native subset of a release FHS. Never signs a release."""

import argparse
import gzip
import hashlib
import json
import os
import plistlib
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


def compressed(folder, name, data):
    # Match the guest recipe, including a zero timestamp and no filename.
    output = folder / (name + ".gz")
    with output.open("xb") as dst, gzip.GzipFile(
        filename="", fileobj=dst, mode="wb", mtime=0, compresslevel=9
    ) as stream:
        stream.write(data)
    return record(name, data) + record(output.name, read(output))


def package(launcher, kernel, initramfs, output):
    mac = output / "fhs/native/macos-arm64"
    linux = output / "fhs/native/linux-arm64"
    output.mkdir(mode=0o700)
    mac.mkdir(parents=True)
    linux.mkdir()
    target = mac / "vzlauncher"
    target.write_bytes(read(launcher))
    subprocess.run(["/usr/bin/codesign", "--verify", "--strict", target], check=True)
    entitlements = subprocess.check_output(
        ["/usr/bin/codesign", "-d", "--entitlements", "-", "--xml", target]
    )
    if plistlib.loads(entitlements) != {"com.apple.security.virtualization": True}:
        raise ValueError("unexpected launcher entitlements")
    raw = read(initramfs)
    meta = json.loads(initramfs.with_name("initramfs.json").read_bytes())
    if digest(raw) != meta["uncompressed_sha256"] or len(raw) != meta["uncompressed_size"]:
        raise ValueError("wrong guest build receipt")
    header = "ww-native-v1 native/macos-arm64\n"
    for field in ("supervisor", "cell", "store"):
        pin = meta[field + "_sha256"]
        if len(pin) != 64 or bytes.fromhex(pin).hex() != pin:
            raise ValueError("invalid guest receipt pin")
        key = "adapter" if field == "cell" else field
        header += f"{key} {pin}\n"
    receipt = record(target.name, read(target))
    receipt += compressed(linux, "kernel", read(kernel))
    receipt += compressed(linux, "initramfs", raw)
    # Retain the five-line receipt for the original offline staging example.
    (output / "inventory").write_text(receipt)
    return publish(mac, header + receipt)


def publish(folder, receipt):
    raw = receipt.encode("ascii")
    (folder / "inventory").write_bytes(raw)
    print(f"{digest(raw)}  fhs/native/{folder.name}/inventory")


def linux_pair(supervisor, adapter, output):
    folder = output / "fhs/native/linux-arm64"
    output.mkdir(mode=0o700)
    folder.mkdir(parents=True)
    receipt = "ww-native-v1 native/linux-arm64\n"
    for name, source in [("ww-native-supervisor", supervisor), ("native-cell", adapter)]:
        data = read(source)
        if data[:6] != b"\x7fELF\x02\x01" or data[18:20] != b"\xb7\x00":
            raise ValueError("expected little-endian Linux ARM64 ELF64")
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

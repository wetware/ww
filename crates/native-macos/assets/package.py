"""Assemble a local development FHS and a separate, unauthenticated build receipt."""

import argparse
import gzip
import hashlib
import os
import shutil
import subprocess
from pathlib import Path


def package(launcher, kernel, initramfs, output):
    subprocess.run(["codesign", "--verify", "--strict", launcher], check=True)
    mac = output / "fhs/native/macos-arm64"
    linux = output / "fhs/native/linux-arm64"
    output.mkdir(mode=0o700)
    mac.mkdir(parents=True)
    linux.mkdir()
    receipt = []

    def record(name, path):
        with path.open("rb") as stream:
            digest = hashlib.file_digest(stream, "sha256").hexdigest()
            receipt.append(f"{name} {os.fstat(stream.fileno()).st_size} {digest}\n")

    shutil.copyfile(launcher, mac / "vzlauncher")
    record("vzlauncher", mac / "vzlauncher")
    for name, source in [("kernel", kernel), ("initramfs", initramfs)]:
        record(name, source)
        target = linux / (name + ".gz")
        with source.open("rb") as src, target.open("xb") as dst:
            with gzip.GzipFile(
                filename="", fileobj=dst, mode="wb", mtime=0, compresslevel=9
            ) as compressed:
                shutil.copyfileobj(src, compressed)
        record(target.name, target)
    (output / "inventory").write_text("".join(receipt))


if __name__ == "__main__":
    os.umask(0o077)
    parser = argparse.ArgumentParser(description=__doc__)
    for key in ("launcher", "kernel", "initramfs", "output"):
        parser.add_argument(key, type=Path)
    package(**vars(parser.parse_args()))

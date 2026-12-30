"""Disposable Apple silicon installer fixture. Never use a distribution key."""

import argparse
import base64
import hashlib
import json
import os
import shutil
import stat
import subprocess
import tempfile
from pathlib import Path


def sha(path):
    with path.open("rb") as source:
        return hashlib.file_digest(source, "sha256").hexdigest()


def require(condition, message):
    if not condition:
        raise ValueError(message)


def inventory(root):
    files = {}
    for path in sorted(root.rglob("*")):
        require(not path.is_symlink(), path)
        if path.is_file():
            files[path.relative_to(root).as_posix()] = sha(path)
    return files


def install(host, digest, baseline, destination, extra=None):
    """The caller supplies reviewed Host and baseline build outputs."""
    require(sha(host) == digest, "wrong development Host")
    expected = json.loads((baseline / "fhs-inventory.json").read_bytes())["files"]
    require(
        inventory(baseline / "fhs") == {row["path"]: row["sha256"] for row in expected},
        "baseline mismatch",
    )
    destination.mkdir(mode=0o700)
    home = destination / "home"
    home.mkdir(mode=0o700)
    env = {
        "HOME": str(home),
        "WW_CONFIGURE_PATH": "0",
        "RAYON_NUM_THREADS": "2",
        "PATH": "/usr/bin:/bin",
        "CI": "1",
    }
    payload = destination / "payload"
    shutil.copytree(baseline / "fhs", payload)
    require(not (payload / "native").exists(), "baseline already includes native files")
    if extra:
        inventory(extra / "native")
        shutil.copytree(extra / "native", payload / "native")
    files = inventory(payload)
    manifest = destination / "CHECKSUMS.txt"
    signature = destination / "CHECKSUMS.txt.sig"
    keys = destination / "keys"
    manifest.write_text(
        f"# sha256\n{digest}  bin/ww/macos/aarch64/ww\n"
        + "".join(f"{pin}  fhs/{name}\n" for name, pin in files.items())
    )
    openssl = shutil.which("openssl")
    require(openssl, "requires OpenSSL with Ed25519 support")

    def crypto(*args):
        return subprocess.check_output([openssl, *args], env=env, cwd=home, timeout=10)

    with tempfile.TemporaryDirectory(dir=destination) as tmp:
        key = Path(tmp) / "development"
        crypto("genpkey", "-algorithm", "Ed25519", "-out", key)
        public = crypto("pkey", "-in", key, "-pubout", "-outform", "DER")
        keys.write_bytes(base64.b64encode(public) + b"\n")
        signed = crypto("pkeyutl", "-sign", "-rawin", "-inkey", key, "-in", manifest)

    def invoke(accept):
        result = subprocess.run(
            [
                host,
                "install",
                "--json",
                "--trusted-release-keys",
                keys,
                "--manifest",
                manifest,
                "--signature",
                signature,
                "--payload",
                payload,
            ],
            cwd=home,
            env=env,
            capture_output=True,
            check=False,
            timeout=180,
            text=True,
        )
        if accept:
            require(result.returncode == 0, result.stderr)
            print(result.stdout.strip())
        else:
            require(result.returncode != 0, "accepted invalid package")
            require(not (home / ".ww/bin/ww").exists(), "partial installation")
            print("rejected", result.stderr.strip()[:500])

    signature.write_bytes(bytes(64))
    invoke(False)
    signature.write_bytes(signed)
    if extra:
        (receipt,) = (payload / "native").glob("*/inventory")
        raw = receipt.read_bytes()
        receipt.write_bytes(raw + b"X")
        invoke(False)
        receipt.write_bytes(raw)
    invoke(True)
    installed = home / ".ww/fhs"
    require(inventory(installed) == files, "installed files differ")
    require(sha(home / ".ww/bin/ww") == digest, "Host changed")
    for path in (installed / "native").rglob("*"):
        if path.is_file():
            require(stat.S_IMODE(path.stat().st_mode) == 0o600, path)
    require(
        (installed / "native").exists() == bool(extra), "unexpected native selection"
    )
    print("verified installed files", len(files), "native", bool(extra))


if __name__ == "__main__":
    os.umask(0o077)
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("host", type=Path)
    parser.add_argument("host_sha256")
    parser.add_argument("baseline", type=Path)
    parser.add_argument("destination", type=Path)
    parser.add_argument("--additional-fhs", type=Path)
    a = parser.parse_args()
    install(
        a.host.resolve(),
        a.host_sha256,
        a.baseline.resolve(),
        a.destination.resolve(),
        a.additional_fhs,
    )

"""Run from this directory with python3 -B -m unittest."""

import argparse
import gzip
import struct
import tempfile
import unittest
from pathlib import Path

import build


class ArchiveTests(unittest.TestCase):
    def test_build_environment_is_controlled(self):
        environment = build.build_environment(
            "a" * 64,
            {
                "PATH": "/usr/bin:/bin",
                "CARGO_HOME": "/cargo",
                "RUSTFLAGS": "-C target-cpu=native",
                "CARGO_ENCODED_RUSTFLAGS": "unsafe",
                "CARGO_BUILD_RUSTFLAGS": "unsafe",
                "CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_RUSTFLAGS": "unsafe",
                "RUSTC": "/tmp/rustc",
                "RUSTC_WRAPPER": "/tmp/wrapper",
                "RUSTC_WORKSPACE_WRAPPER": "/tmp/workspace",
                "CARGO_BUILD_RUSTC": "/tmp/cargo-rustc",
                "CARGO_PROFILE_RELEASE_DEBUG": "2",
                "CARGO_PROFILE_RELEASE_LTO": "fat",
                "SOURCE_DATE_EPOCH": "123",
                "LC_ALL": "C.UTF-8",
                "TZ": "America/New_York",
                "CARGO_INCREMENTAL": "1",
                "STORE_PIN": "old",
            },
        )
        self.assertEqual(environment["STORE_PIN"], "a" * 64)
        self.assertEqual(environment["SOURCE_DATE_EPOCH"], "0")
        self.assertEqual(environment["LC_ALL"], "C")
        self.assertEqual(environment["TZ"], "UTC")
        self.assertEqual(environment["CARGO_INCREMENTAL"], "0")
        self.assertEqual(environment["PATH"], "/usr/bin:/bin")
        self.assertEqual(environment["CARGO_HOME"], "/cargo")
        for key in (
            "RUSTFLAGS",
            "CARGO_ENCODED_RUSTFLAGS",
            "CARGO_BUILD_RUSTFLAGS",
            "CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_RUSTFLAGS",
            "RUSTC",
            "RUSTC_WRAPPER",
            "RUSTC_WORKSPACE_WRAPPER",
            "CARGO_BUILD_RUSTC",
            "CARGO_PROFILE_RELEASE_DEBUG",
            "CARGO_PROFILE_RELEASE_LTO",
        ):
            self.assertNotIn(key, environment)

    def test_exact_payload_and_deterministic_compression(self):
        raw = build.archive(b"init", b"supervisor", b"cell")
        packed = build.compress(raw)
        self.assertEqual(
            packed, build.compress(build.archive(b"init", b"supervisor", b"cell"))
        )
        self.assertEqual(gzip.decompress(packed), raw)
        offset = 0
        files = {}
        while offset < len(raw):
            self.assertEqual(raw[offset : offset + 6], b"070701")
            fields = [
                int(raw[i : i + 8], 16) for i in range(offset + 6, offset + 110, 8)
            ]
            self.assertEqual((fields[2], fields[3], fields[5]), (0, 0, 0))
            name_end = offset + 110 + fields[11]
            name = raw[offset + 110 : name_end - 1].decode()
            payload = (name_end + 3) & ~3
            end = payload + fields[6]
            self.assertNotIn(name, files)
            files[name] = (fields[1], raw[payload:end])
            offset = (end + 3) & ~3
        self.assertEqual(
            files,
            {
                "dev": (0o40755, b""),
                "dev/console": (0o20600, b""),
                "init": (0o100755, b"init"),
                "bin": (0o40755, b""),
                "bin/ww-native-supervisor": (0o100755, b"supervisor"),
                "bin/native-cell": (0o100755, b"cell"),
                "TRAILER!!!": (0, b""),
            },
        )

    def test_bad_digest_and_wrong_architecture(self):
        with tempfile.TemporaryDirectory() as root:
            binary = Path(root) / "image"
            binary.write_bytes(b"\x7fELF\x02\x01" + bytes(58))
            with self.assertRaisesRegex(ValueError, "digest mismatch"):
                build.read_elf(binary, "0" * 64)
            with self.assertRaisesRegex(ValueError, "AArch64"):
                build.read_elf(binary, build.digest(binary.read_bytes()))

    def test_strict_store_pin(self):
        self.assertEqual(build.store_pin("a" * 64), "a" * 64)
        for pin in ["a" * 63, "a" * 65, "A" * 64, "g" * 64, "a" * 64 + "\n"]:
            with self.assertRaises(argparse.ArgumentTypeError):
                build.store_pin(pin)

    def test_missing_loader_or_invalid_headers(self):
        with tempfile.TemporaryDirectory() as root:
            binary = Path(root) / "image"
            elf = bytearray(176)
            elf[:6] = b"\x7fELF\x02\x01"
            elf[18:20] = b"\xb7\x00"
            struct.pack_into("<Q", elf, 32, 64)
            struct.pack_into("<HH", elf, 54, 56, 2)
            struct.pack_into("<I", elf, 64, 1)
            struct.pack_into("<I", elf, 120, 3)
            for data in [elf, elf[:-1]]:
                binary.write_bytes(data)
                with self.assertRaises(ValueError):
                    build.read_elf(binary)

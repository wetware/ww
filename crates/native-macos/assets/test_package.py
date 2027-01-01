"""Run from this directory with python3 -B -m unittest."""

import hashlib
import json
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent / "guest"))

import build as guest
import package


def digest(data):
    return hashlib.sha256(data).hexdigest()


class GuestPackage(unittest.TestCase):
    def fixture(self):
        store = "a" * 64
        init = f"stage-zero --store-sha256 {store}".encode()
        supervisor = b"supervisor"
        adapter = b"cell"
        raw = guest.archive(init, supervisor, adapter)
        meta = {
            "observer": False,
            "observe_fds": False,
            "store_sha256": store,
            "init_sha256": digest(init),
            "supervisor_sha256": digest(supervisor),
            "cell_sha256": digest(adapter),
            "uncompressed_sha256": digest(raw),
            "uncompressed_size": len(raw),
        }
        return init, supervisor, adapter, raw, meta

    def verify(self, raw, meta):
        return package.verify_guest(raw, meta)

    def test_accepts_exact_distribution_layout_and_rejects_observers(self):
        init, supervisor, adapter, raw, meta = self.fixture()
        pins = self.verify(raw, meta)
        self.assertEqual(
            pins,
            {
                "init": digest(init),
                "supervisor": digest(supervisor),
                "cell": digest(adapter),
                "store": meta["store_sha256"],
            },
        )
        for key, value in [
            ("observer", True),
            ("observe_fds", True),
            ("observer", None),
            ("observe_fds", "false"),
            ("observer", 0),
        ]:
            bad = dict(meta)
            bad[key] = value
            with self.subTest(key=key, value=value), self.assertRaisesRegex(
                ValueError, "instrumented guest"
            ):
                self.verify(raw, bad)

    def test_rejects_receipt_and_archive_mismatches(self):
        _, supervisor, adapter, raw, meta = self.fixture()
        for mutation in (
            lambda m: m.update(uncompressed_sha256="0" * 64),
            lambda m: m.update(uncompressed_size=len(raw) + 1),
            lambda m: m.update(init_sha256="A" * 64),
            lambda m: m.pop("init_sha256"),
            lambda m: m.update(supervisor_sha256="0" * 64),
            lambda m: m.update(cell_sha256="0" * 64),
        ):
            bad = dict(meta)
            mutation(bad)
            with self.assertRaises(ValueError):
                self.verify(raw, bad)

        for bad_raw in (
            raw + b"X",
            raw[:-1],
        ):
            bad = dict(meta)
            bad["uncompressed_sha256"] = digest(bad_raw)
            bad["uncompressed_size"] = len(bad_raw)
            with self.assertRaises(ValueError):
                self.verify(bad_raw, bad)

        layout = bytearray(raw)
        layout[14:22] = b"000081a4"
        bad = dict(meta)
        bad["uncompressed_sha256"] = digest(layout)
        bad["uncompressed_size"] = len(layout)
        with self.assertRaisesRegex(ValueError, "metadata"):
            self.verify(bytes(layout), bad)

        padding = bytearray(raw)
        padding[114] = 1
        bad = dict(meta)
        bad["uncompressed_sha256"] = digest(padding)
        bad["uncompressed_size"] = len(padding)
        with self.assertRaisesRegex(ValueError, "padding"):
            self.verify(bytes(padding), bad)

        other = guest.archive(f"stage-zero --store-sha256 {meta['store_sha256']}".encode(), supervisor, b"other")
        bad = dict(meta)
        bad["uncompressed_sha256"] = digest(other)
        bad["uncompressed_size"] = len(other)
        with self.assertRaisesRegex(ValueError, "guest cell"):
            self.verify(other, bad)

    def test_rejects_missing_store_pin_or_check_argument(self):
        init, supervisor, adapter, raw, meta = self.fixture()
        for bad_init in (
            b"stage-zero without store pin --store-sha256",
            f"stage-zero --store-sha256 {meta['store_sha256']}".replace(
                "--store-sha256", "--other"
            ).encode(),
        ):
            bad_raw = guest.archive(bad_init, supervisor, adapter)
            bad = dict(meta)
            bad["init_sha256"] = digest(bad_init)
            bad["uncompressed_sha256"] = digest(bad_raw)
            bad["uncompressed_size"] = len(bad_raw)
            with self.assertRaisesRegex(ValueError, "store mismatch"):
                self.verify(bad_raw, bad)

    def test_package_rejects_instrumented_guest_before_creating_output(self):
        with tempfile.TemporaryDirectory() as root:
            root = Path(root)
            _, _, _, raw, meta = self.fixture()
            meta["observer"] = True
            (root / "initramfs.cpio").write_bytes(raw)
            (root / "initramfs.json").write_text(json.dumps(meta))
            (root / "launcher").write_bytes(b"launcher")
            (root / "kernel").write_bytes(b"kernel")
            output = root / "out"
            with self.assertRaisesRegex(ValueError, "instrumented guest"):
                package.package(
                    root / "launcher",
                    root / "kernel",
                    root / "initramfs.cpio",
                    output,
                )
            self.assertFalse(output.exists())


if __name__ == "__main__":
    unittest.main()

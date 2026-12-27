#!/usr/bin/env python3
"""Regression checks for the Fast P3 native Cargo CID input preflight."""

import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "scripts/ensure_p3_cid_inputs.sh"
CID_NAMES = ("default-config.cid", "std-namespace.cid")


class P3CidPreflight(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        # Copy the script into a disposable repository so default and relative
        # target resolution do not touch this checkout's target directory.
        self.repo = self.root / "repo"
        (self.repo / "scripts").mkdir(parents=True)
        self.script = self.repo / "scripts" / SCRIPT.name
        shutil.copyfile(SCRIPT, self.script)
        self.script.chmod(0o755)
        self.work = self.root / "work"
        self.work.mkdir()

    def run_preflight(self, **environment):
        env = dict(os.environ)
        env.pop("CARGO_TARGET_DIR", None)
        env["P3_TARGET_DIR"] = str(self.repo / "target" / "p3")
        env.update(environment)
        return subprocess.run(
            ["bash", str(self.script)],
            cwd=self.work,
            env=env,
            capture_output=True,
            text=True,
            timeout=30,
        )

    def test_missing_files_are_created_empty_in_the_native_target(self):
        guest_target = self.repo / "target" / "p3"
        guest_artifact = guest_target / "wasm32-wasip3" / "release" / "topic_probe.wasm"
        guest_artifact.parent.mkdir(parents=True)
        guest_artifact.write_bytes(b"guest component")
        guest_mtime = guest_artifact.stat().st_mtime_ns

        result = self.run_preflight()
        self.assertEqual(result.returncode, 0, result.stderr)
        for name in CID_NAMES:
            path = self.repo / "target" / name
            self.assertTrue(path.is_file(), path)
            self.assertEqual(path.read_bytes(), b"", path)
            self.assertFalse((guest_target / name).exists(), name)
        self.assertEqual(guest_artifact.read_bytes(), b"guest component")
        self.assertEqual(guest_artifact.stat().st_mtime_ns, guest_mtime)

    def test_populated_files_keep_bytes_and_modification_times(self):
        target = self.repo / "target"
        target.mkdir()
        populated = target / "default-config.cid"
        populated.write_bytes(b"bafydefault-cid\n")
        populated.chmod(0o640)
        old_time = 946684800_123456789
        os.utime(populated, ns=(old_time, old_time))
        # Keep an existing empty input too; it must not be rewritten.
        existing_empty = target / "std-namespace.cid"
        existing_empty.write_bytes(b"")
        existing_empty.chmod(0o600)
        os.utime(existing_empty, ns=(old_time, old_time))

        result = self.run_preflight()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(populated.read_bytes(), b"bafydefault-cid\n")
        self.assertEqual(populated.stat().st_mtime_ns, old_time)
        self.assertEqual(populated.stat().st_mode & 0o777, 0o640)
        self.assertEqual(existing_empty.read_bytes(), b"")
        self.assertEqual(existing_empty.stat().st_mtime_ns, old_time)
        self.assertEqual(existing_empty.stat().st_mode & 0o777, 0o600)

    def test_absolute_and_relative_cargo_target_dirs_match_build_rs(self):
        absolute = self.root / "absolute-target"
        result = self.run_preflight(CARGO_TARGET_DIR=str(absolute))
        self.assertEqual(result.returncode, 0, result.stderr)
        for name in CID_NAMES:
            self.assertEqual((absolute / name).read_bytes(), b"")
            self.assertFalse((self.repo / "target" / name).exists())

        relative = "relative-target"
        result = self.run_preflight(CARGO_TARGET_DIR=relative)
        self.assertEqual(result.returncode, 0, result.stderr)
        for name in CID_NAMES:
            self.assertEqual((self.repo / relative / name).read_bytes(), b"")
            self.assertFalse((self.work / relative / name).exists())


if __name__ == "__main__":
    unittest.main()

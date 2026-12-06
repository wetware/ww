"""Offline gate tests with a tiny Git repository and two Cargo lockfiles."""
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

CHECK = Path(__file__).resolve().parents[1] / "scripts/check_wasmtime_security.py"
FAMILY = ("wasmtime", "wasmtime-wasi", "wasmtime-wasi-io", "cranelift-codegen")


class GateTest(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.repo = self.root / "source"
        self.repo.mkdir()
        (self.root / "fuzz").mkdir()
        self.git("init", "-q")
        self.git("config", "user.name", "Fixture")
        self.git("config", "user.email", "fixture@example.org")
        self.issue = "GHSA-aaaa-bbbb-cccc"
        (self.repo / "RELEASES.md").write_text(f"## 1.1\n{self.issue}\n## 1.0\n")
        self.git("add", "RELEASES.md")
        self.stale = self.commit("original")
        self.fixed = self.commit("upstream correction")
        self.advisory = {"id": self.issue, "severity": "high", "paths": ["engine"]}
        self.lock(self.fixed)

    def git(self, *args):
        return subprocess.check_output(["git", "-C", self.repo, *args], text=True).strip()

    def commit(self, content):
        (self.repo / "engine").write_text(content)
        self.git("add", "engine")
        self.git("commit", "-qm", content)
        return self.git("rev-parse", "HEAD")

    def lock(self, pin):
        for lock in ["Cargo.lock", "fuzz/Cargo.lock"]:
            (self.root / lock).write_text("".join(
                f'[[package]]\nname = "{name}"\nversion = "1.0.0"\n'
                f'source = "git+https://github.com/wetware/wasmtime?rev={pin}#{pin}"\n'
                for name in FAMILY))

    def check(self, code, message):
        ledger = self.root / "ledger.json"
        ledger.write_text(json.dumps({"release": "1.1", "reviewed_after": "1.0",
                                      "upstream": self.fixed, "advisories": [self.advisory]}))
        result = subprocess.run(
            [sys.executable, CHECK, "--root", self.root, "--ledger", ledger,
             "--source", self.repo], capture_output=True, text=True)
        self.assertEqual(result.returncode, code, result.stdout + result.stderr)
        self.assertIn(message, result.stdout + result.stderr)

    def test_stale(self):
        self.lock(self.stale)
        self.check(1, "unresolved")

    def test_fixed(self):
        self.check(0, "fixed")

    def test_reverted_fix(self):
        self.lock(self.commit("original"))
        self.check(1, "unresolved")

    def test_backport(self):
        self.git("checkout", "-q", self.stale)
        self.lock(self.commit("reviewed equivalent correction"))
        self.advisory["backport"] = {
            "reviewer": "fixture reviewer", "reason": "reviewed equivalent correction",
            "blobs": {"engine": self.git("rev-parse", "HEAD:engine")}}
        self.check(0, "reviewed backport")
        self.lock(self.stale)
        self.check(1, "unresolved")

    def test_missing_advisory(self):
        self.advisory["id"] = "another-advisory"
        self.check(1, "upstream advisory missing")

    def test_unknown(self):
        self.advisory.update(status="unknown", reason="platform review pending")
        self.check(1, "unknown")

    def test_unresolved(self):
        self.advisory.update(status="unresolved", reason="review pending")
        self.check(1, "review pending")

    def test_optional_crate_appears_in_fuzz(self):
        self.advisory.update(absent="wasmtime-wasi-http", reason="affected host adapter")
        self.check(0, "not applicable")
        lock = self.root / "fuzz/Cargo.lock"
        extra = lock.read_text().split("[[package]]")[1].replace('"wasmtime"', '"wasmtime-wasi-http"')
        lock.write_text(lock.read_text() + "[[package]]" + extra)
        self.check(1, "unknown")

    def test_registry_fix_requires_resolved_edge_in_both_locks(self):
        checksum = "a" * 64
        self.advisory["locked"] = [{"name": "parser", "version": "2", "checksum": checksum,
                                    "parents": ["wasmtime"]}]
        for lock in (self.root / "Cargo.lock", self.root / "fuzz/Cargo.lock"):
            packages = lock.read_text().replace('name = "wasmtime"', 'name = "wasmtime"\ndependencies = ["parser 2"]')
            for version in ("1", "2"):
                packages += (f'[[package]]\nname = "parser"\nversion = "{version}"\n'
                             'source = "registry+https://github.com/rust-lang/crates.io-index"\n'
                             f'checksum = "{checksum}"\n')
            lock.write_text(packages)
        self.check(0, "fixed")
        lock.write_text(lock.read_text().replace('"parser 2"', '"parser 1"'))
        self.check(1, "locked dependency")

    def test_fuzz_source_drift(self):
        lock = self.root / "fuzz/Cargo.lock"
        lock.write_text(lock.read_text().replace(self.fixed, self.stale, 2))
        self.check(1, "Cargo.lock")


if __name__ == "__main__":
    unittest.main()

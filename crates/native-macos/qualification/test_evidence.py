"""Negative controls. No launcher, driver or guest needed."""

import json
import sys
import tempfile
import unittest
from pathlib import Path

from audit import correlate, ownership
from diagnostics import observe
from guard import guard
from run import stage


class Evidence(unittest.TestCase):
    def setUp(self):
        self.instance = "ba" * 32
        self.snapshot = {"events_local": "oom_kill 0", "peak": 300}
        self.trace = dict(
            wall_ms=1000,
            exit=dict(at_us=1000010, raw=9, signal=9, code=None),
            admission=self.snapshot.copy(),
            selected="deadline",
            deadline_fired_us=1000000,
            selected_us=1000000,
            first_kill=dict(trigger="deadline", at_us=1000001, result=dict(ok=True)),
            after_reap=None,
        )

    def console(self):
        data = dict(
            instance=self.instance,
            version=1,
            pid=35,
            cleanup_verified=True,
            trace=self.trace,
            before_delete=self.snapshot,
            before_delete_us=1000020,
        )
        return b"ww-exit " + json.dumps(data).encode() + b"\r\n"

    def test_deadline_and_local_counters(self):
        self.snapshot["events_local"] = "oom_kill 1"
        record = observe(self.console(), self.instance, 137, 1000)
        self.assertEqual(record["local_oom_kill_delta"], 1)
        self.assertEqual(record["first_request"], "deadline")
        self.trace.update(deadline_fired_us=999999, selected_us=999999)
        with self.assertRaisesRegex(ValueError, "early deadline"):
            observe(self.console(), self.instance, 137, 1000)

    def test_reject_ambiguous_evidence(self):
        good = self.console()
        for bad in (
            b"",
            good.replace(b'"cleanup_verified": true, ', b""),
            good.replace(b'"cleanup_verified": true', b'"cleanup_verified": false'),
            good.replace(b'"cleanup_verified": true', b'"cleanup_verified": 1'),
            good + good,
            b"x" + good,
            good[:-6],
            good.replace(self.instance.encode(), b"a" * 64),
            good.replace(b'"raw": 9', b'"raw": 0'),
            good.replace(b'"pid": 35', b'"pid": 35, "pid": 35'),
        ):
            with self.subTest(bad=bad), self.assertRaises(ValueError):
                observe(bad, self.instance, 137, 1000)

    def test_ownership_parity_requires_exact_archive_metadata(self):
        alps = (
            b"verified snapshot paths=520 owners={(0, 0), (0, 42)} "
            b"setid=0 hardlink_groups=0\r\n"
        )
        rust = (
            b"verified snapshot paths=27841 owners={(0, 0), (0, 4), (0, 8), "
            b"(0, 42), (0, 43), (0, 50), (0, 101), (42, 0)} "
            b"setid=16 hardlink_groups=5\r\n"
        )
        ownership("exit", alps)
        ownership("cargo", rust)
        ownership("authority", rust)
        ownership("clean-refusal", alps + alps)
        for case, console in [
            ("exit", b""),
            ("exit", alps.replace(b" (0, 42)", b"")),
            ("exit", alps.replace(b"520", b"519")),
            ("exit", alps + alps),
            ("clean-refusal", alps),
            ("clean-refusal", alps + alps + alps),
            ("cargo", alps),
            ("cargo", rust.replace(b"setid=16", b"setid=0")),
            ("authority", rust.replace(b"(42, 0)", b"(42, 1)")),
        ]:
            with self.subTest(case=case, console=console), self.assertRaises(ValueError):
                ownership(case, console)

    def test_denial_requires_no_dispatch_or_activity(self):
        host = """Host revision=abc
Host reservation case=Withheld Events { dispatches: 0, refusals: 0, waits: 0, exit: None, closed: true }
test native_cell_linux_supervisor ... ok
test result: ok. 1 passed; 0 failed"""
        census = b"ww-observe processes=0 cgroups=0 mounts=0 state=0\n"
        self.assertIsNone(correlate("withheld", host, census, "abc"))
        for h, c in [
            (host.replace("dispatches: 0", "dispatches: 1"), census),
            (host, census + self.console()),
            (host, b""),
            (host, census.replace(b"state=0", b"state=1") + census),
        ]:
            with self.assertRaises(ValueError):
                correlate("withheld", h, c, "abc")

    def test_staging_bounds(self):
        with tempfile.TemporaryDirectory() as root:
            src = Path(root) / "input"
            src.write_bytes(b"abc")
            for n in (2, 3, 4):
                with self.assertRaises(ValueError):
                    stage(src, Path(root) / str(n), n, "0" * 64)

    @unittest.skipUnless(sys.platform == "darwin", "Darwin process footprint")
    def test_guard_interrupts_stalled_worker(self):
        with tempfile.TemporaryDirectory() as root:
            folder = Path(root) / "trial"
            with self.assertRaisesRegex(ValueError, "quarantine"):
                guard(
                    folder,
                    [sys.executable, "-c", "import time; time.sleep(5)"],
                    outer=0.2,
                )
            result = json.loads((folder / "guard.json").read_text())
            self.assertEqual(result["stop_reason"], "wall")
            self.assertNotEqual(result["worker_exit"], 0)

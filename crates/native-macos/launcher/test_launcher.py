"""Opt-in real VM tests for the private control protocol. No workload RPC."""

import contextlib
import json
import os
import select
import socket
import subprocess
import tempfile
import time
import unittest
from pathlib import Path


@unittest.skipUnless(
    os.environ.get("WW_VZ_TEST") == "1", "requires trusted boot assets"
)
class Launcher(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.state = Path(directory.name).resolve()

    @contextlib.contextmanager
    def launch(self, *extra, domain=None, idle_ms=300):
        with contextlib.ExitStack() as stack:
            peer, inherited = socket.socketpair()
            stack.enter_context(peer)
            stack.enter_context(inherited)
            cmd = [
                os.environ["WW_VZ_LAUNCHER"],
                "--kernel",
                os.environ["WW_VZ_KERNEL"],
                "--initrd",
                os.environ["WW_VZ_INITRD"],
                "--store",
                os.environ["WW_VZ_STORE"],
                "--image",
                os.environ["WW_VZ_IMAGE"],
                "--domain",
                domain or "a" * 64,
                "--state",
                self.state,
                "--rpc-fd",
                str(inherited.fileno()),
                "--idle-ms",
                str(idle_ms),
                *extra,
            ]
            with subprocess.Popen(
                cmd,
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                bufsize=0,
                pass_fds=(inherited.fileno(),),
            ) as vm:
                inherited.close()
                try:
                    yield vm, peer
                finally:
                    vm.stdin.close()
                    try:
                        vm.wait(timeout=20)
                    except subprocess.TimeoutExpired:
                        vm.kill()
                        raise

    def event(self, vm, name):
        self.assertTrue(select.select([vm.stdout], [], [], 15)[0], name)
        record = json.loads(vm.stdout.readline())
        self.assertEqual(record["event"], name, record)
        return record["reason"]

    def connect(self, vm):
        for name in ("starting", "started", "connected"):
            self.event(vm, name)

    def test_idle_only_after_busy_release(self):
        with self.launch() as (vm, _):
            self.connect(vm)
            # Simulate the Host acknowledgements without admitting any work.
            vm.stdin.write(b"RB")
            self.event(vm, "ready")
            self.event(vm, "busy")
            time.sleep(0.5)
            vm.stdin.write(b"I")
            self.event(vm, "idle")
            self.assertEqual(self.event(vm, "draining"), "idle")
            self.assertEqual(self.event(vm, "stopped"), "guest")
            self.assertEqual(vm.wait(timeout=3), 0)

    def test_domain_lock(self):
        with self.launch() as (vm, _):
            self.connect(vm)
            with self.launch() as (other, _):
                self.assertEqual(self.event(other, "rejected"), "domain unavailable")
                self.assertEqual(other.wait(timeout=3), 2)
            vm.stdin.write(b"F")
            self.assertEqual(self.event(vm, "forcing"), "requested")
            self.assertEqual(vm.wait(timeout=7), 1)

    def test_independent_domains_run_concurrently(self):
        with self.launch(domain="a" * 64, idle_ms=2000) as (a, _), self.launch(
            domain="b" * 64, idle_ms=2000
        ) as (b, _):
            self.connect(a)
            self.connect(b)
            for vm in (a, b):
                vm.stdin.write(b"RB")
                self.event(vm, "ready")
                self.event(vm, "busy")
            for vm in (a, b):
                vm.stdin.write(b"I")
                self.event(vm, "idle")
            for vm in (a, b):
                vm.stdin.write(b"Q")
                self.assertEqual(self.event(vm, "draining"), "requested")
                self.assertEqual(self.event(vm, "stopped"), "guest")
                self.assertEqual(vm.wait(timeout=3), 0)

    def test_domain_reusable_after_clean_exit(self):
        for _ in range(2):
            with self.launch(domain="c" * 64, idle_ms=2000) as (vm, _):
                self.connect(vm)
                vm.stdin.write(b"RB")
                self.event(vm, "ready")
                self.event(vm, "busy")
                vm.stdin.write(b"I")
                self.event(vm, "idle")
                vm.stdin.write(b"Q")
                self.assertEqual(self.event(vm, "draining"), "requested")
                self.assertEqual(self.event(vm, "stopped"), "guest")
                self.assertEqual(vm.wait(timeout=3), 0)

    def test_connection_loss(self):
        for reason in ("rpc_lost", "control_lost", "signal", "invalid_transition"):
            with self.subTest(reason=reason), self.launch() as (vm, peer):
                self.connect(vm)
                if reason == "rpc_lost":
                    peer.close()
                elif reason == "control_lost":
                    vm.stdin.close()
                elif reason == "signal":
                    vm.terminate()
                else:
                    vm.stdin.write(b"B")
                self.assertEqual(self.event(vm, "draining"), reason)
                self.assertEqual(self.event(vm, "stopped"), "unexpected")
                self.assertEqual(vm.wait(timeout=3), 1)

    def test_lost_event_reader(self):
        with self.launch() as (vm, _):
            self.connect(vm)
            vm.stdout.close()
            vm.stdin.write(b"R")
            self.assertEqual(vm.wait(timeout=18), 1)

    def test_cannot_reopen_after_idle(self):
        with self.launch() as (vm, _):
            self.connect(vm)
            for byte, name in [(b"R", "ready"), (b"B", "busy"), (b"I", "idle")]:
                vm.stdin.write(byte)
                self.event(vm, name)
            vm.stdin.write(b"B")
            self.assertEqual(self.event(vm, "draining"), "invalid_transition")
            self.assertEqual(vm.wait(timeout=15), 1)

    def test_reject_disk_before_start(self):
        disk = self.state / "workspace.raw"
        disk.write_bytes(bytes(512))
        disk.chmod(0o600)
        for size, generation in [(512, "0" * 32)]:
            with self.launch(
                "--disk", disk, "--disk-bytes", str(size), "--generation", generation
            ) as (vm, _):
                self.assertIn("unknown option", self.event(vm, "rejected"))
                self.assertEqual(vm.wait(timeout=3), 2)


if __name__ == "__main__":
    unittest.main()

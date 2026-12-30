"""Both roles are local subprocess doubles. This script never boots Linux."""

import asyncio
import json
import os
import socket
import sys
import tempfile
import time
import unittest
from pathlib import Path
from unittest.mock import patch

from relay import run

DATA = bytes(range(256)) * 1025


def frame(event, reason=""):
    return (
        json.dumps(dict(reason=reason, ms=3.25, event=event), separators=(", ", ": "))
        + "\n"
    ).encode()


def readexact(s, count):
    b = bytearray()
    while len(b) < count:
        part = s.recv(count - len(b))
        if not part:
            raise EOFError
        b.extend(part)
    return bytes(b)


def fake_vm(mode):
    s = socket.socket(fileno=int(sys.argv[-1]))
    for name in ["starting", "started", "connected"]:
        os.write(1, frame(name))
    if mode == "hang":
        time.sleep(20)
    assert readexact(s, len(DATA)) == DATA
    s.sendall(DATA[::-1])
    for command, name in [(b"R", "ready"), (b"B", "busy"), (b"I", "idle")]:
        assert os.read(0, 1) == command
        line = frame(name)
        os.write(1, line[:4])
        os.write(1, line[4:])
    assert os.read(0, 1) == b"Q"
    if mode == "failure":
        os.write(1, frame("forcing", "drain_timeout") + frame("failed", "forced"))
        sys.exit(1)
    if mode == "eof-first":
        s.shutdown(socket.SHUT_RDWR)
        time.sleep(0.04)
    os.write(1, frame("draining", "requested"))
    if mode == "drain-first":
        time.sleep(0.04)
    s.close()
    if mode != "missing":
        os.write(1, frame("stopped", "guest"))
    os.close(1)
    time.sleep(0.07)
    sys.exit(2 if mode == "nonzero" else 0)


def fake_host(mode):
    def connect(var):
        path = os.environ[var]
        assert Path(path).parent.stat().st_mode & 0o777 == 0o700
        sock = socket.socket(socket.AF_UNIX)
        sock.settimeout(3)
        sock.connect(path)
        return sock

    if mode == "hang":
        time.sleep(20)
    if mode == "drain-first":
        ctrl = connect("WW_TEST_NATIVE_CONTROL")
    rpc = connect("WW_TEST_NATIVE_SOCKET")
    rpc.sendall(DATA)
    assert readexact(rpc, len(DATA)) == DATA[::-1]
    if mode != "drain-first":
        ctrl = connect("WW_TEST_NATIVE_CONTROL")
    with rpc, ctrl, ctrl.makefile("rb") as lines:
        for byte, name in [(b"R", "ready"), (b"B", "busy"), (b"I", "idle")]:
            ctrl.sendall(byte)
            assert lines.readline() == frame(name)
        if mode == "early":
            rpc.shutdown(socket.SHUT_WR)
            time.sleep(0.06)
        ctrl.sendall(b"Q")
        if mode == "failure":
            assert lines.readline() == frame("forcing", "drain_timeout")
            assert lines.readline() == frame("failed", "forced")
        else:
            if mode == "eof-first":
                assert rpc.recv(1) == b""
            assert lines.readline() == frame("draining", "requested")
            if mode != "eof-first":
                assert rpc.recv(1) == b""
            if mode != "missing":
                assert lines.readline() == frame("stopped", "guest")
        t = time.monotonic()
        code = {"failure": 1, "nonzero": 2}.get(mode, 0)
        assert lines.readline() == b'{"event":"exited","code":%d}\n' % code
        if mode not in ("failure", "missing"):
            assert time.monotonic() - t > 0.04
        assert lines.readline() == b""


class RelayTests(unittest.TestCase):
    def check_mode(self, mode, ok):
        with tempfile.TemporaryDirectory() as root:
            out = Path(root) / "evidence"
            cmd = [sys.executable, "-B", __file__]
            result = asyncio.run(
                run(
                    cmd + ["vm", mode],
                    cmd + ["host", mode],
                    {},
                    out,
                    deadline=0.5 if mode == "hang" else 5,
                )
            )
            debug = (
                result,
                (out / "guest.log").read_text(),
                (out / "host.log").read_text(),
            )
            self.assertEqual(result["qualified"], ok, debug)
            if mode != "hang":
                self.assertEqual(result.get("host_exit"), 0, debug)
            else:
                self.assertIn("TimeoutError", str(result["faults"]), debug)
            with self.assertRaises(ProcessLookupError):
                os.kill(result["launcher_pid"], 0)

    def test_cancel_before_launch(self):
        with tempfile.TemporaryDirectory() as root:
            out = Path(root) / "evidence"
            with patch(
                "asyncio.create_subprocess_exec", side_effect=asyncio.CancelledError
            ):
                with self.assertRaises(asyncio.CancelledError):
                    asyncio.run(run([], [], {}, out))
            record = json.loads((out / "result.json").read_text())
            self.assertFalse(record["qualified"])
            self.assertIn("cancelled", record["faults"])

    def test_cancel_after_connect(self):
        async def cancel(out):
            cmd = [sys.executable, "-B", __file__]
            task = asyncio.create_task(
                run(cmd + ["vm", "hang"], cmd + ["host", "hang"], {}, out, deadline=5)
            )
            async with asyncio.timeout(3):
                while not (out / "pids").exists() or (out / "pids").read_text().split()[
                    -1:
                ] in ([], ["0"]):
                    await asyncio.sleep(0.01)
            task.cancel()
            with self.assertRaises(asyncio.CancelledError):
                await task
            record = json.loads((out / "result.json").read_text())
            self.assertFalse(record["qualified"])
            self.assertIn("cancelled", record["faults"])
            for role in ["host", "launcher"]:
                with self.assertRaises(ProcessLookupError):
                    os.kill(record[role + "_pid"], 0)

        with tempfile.TemporaryDirectory() as root:
            asyncio.run(cancel(Path(root) / "evidence"))

    def test_eof_first(self):
        self.check_mode("eof-first", True)

    def test_draining_first(self):
        self.check_mode("drain-first", True)

    def test_early_eof(self):
        self.check_mode("early", False)

    def test_nonzero(self):
        self.check_mode("nonzero", False)

    def test_missing_stopped(self):
        self.check_mode("missing", False)

    def test_failure_forwarded(self):
        self.check_mode("failure", False)

    def test_deadline(self):
        self.check_mode("hang", False)


if __name__ == "__main__":
    if len(sys.argv) > 2 and sys.argv[1] in ("vm", "host"):
        (fake_vm if sys.argv[1] == "vm" else fake_host)(sys.argv[2])
    else:
        unittest.main()

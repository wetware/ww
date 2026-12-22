"""Private #1137 fixture. A real POSIX pipe and a deterministic read scheduler."""
import asyncio
import codecs
import os
import unittest
from contextlib import contextmanager
from dataclasses import dataclass


class Pipe:
    """Caller owns the endpoints. Only this object reads or closes them."""

    def __init__(self):
        self.reader, self.writer = os.pipe()
        os.set_blocking(self.reader, False)
        self.transferred = 0

    def send(self, data):
        assert os.write(self.writer, data) == len(data)

    def transfer(self):
        try:
            data = os.read(self.reader, 32)
        except BlockingIOError:
            return ("zero", None)
        start = self.transferred
        self.transferred += len(data)
        return ("bytes", (start, data)) if data else ("eof", None)

    def finish(self):
        os.close(self.writer)
        self.writer = None

    def close(self):
        os.close(self.reader)
        if self.writer is not None:
            self.finish()


@dataclass
class Reservation:
    ticket: int
    alias: str
    staging: object = None
    outcome: object = None
    interrupted: bool = False
    cleanup: bool = False


class View:
    """One reader. Read, delivery and cleanup barriers are independent."""

    def __init__(self, limit):
        self.limit = limit
        self.next_ticket = 0
        self.reservation = None
        self.unavailable = False
        self.terminal = None
        self.source_end = None
        self.unread = b""
        self.confirmed = self.cursor = self.start = 0
        self.payload = bytearray()
        self.pending_cr = None
        self.utf8 = codecs.getincrementaldecoder("utf-8")("strict")
        self.scalar_start = 0
        self.deliveries = []
        self.read_outcomes = []
        self.retired = False

    def demand(self, alias, projection="lossless"):
        if self.retired:
            return ("closed",)
        if self.reservation:
            return ("busy",)
        if self.unavailable:
            return ("uncertain",)
        if self.terminal:
            return self.terminal
        while self.unread:
            byte, self.unread = self.unread[0], self.unread[1:]
            if not self.utf8.getstate()[0]:
                self.scalar_start = self.cursor
            self.cursor += 1
            try:
                scalar = self.utf8.decode(bytes([byte]))
            except UnicodeDecodeError:
                return self.latch("malformed", self.scalar_start)
            if scalar:
                result = self.accept(scalar, projection)
                if result:
                    return result

        if self.source_end == "reset":
            return self.latch("upstream", self.cursor, "reset")
        if self.source_end == "eof":
            if self.utf8.getstate()[0]:
                return self.latch("truncated", self.scalar_start, self.cursor)
            if self.pending_cr is not None:
                if not self.append("\r", self.pending_cr):
                    return self.terminal
                self.pending_cr = None
            if self.payload:
                return self.emit("eof", projection)
            return self.latch("eof")

        self.next_ticket += 1
        self.reservation = Reservation(self.next_ticket, alias)
        return ("pending", self.next_ticket)

    def latch(self, *fault):
        self.terminal = fault
        return fault

    def append(self, scalar, start):
        encoded = scalar.encode("utf-8")
        if len(self.payload) + len(encoded) > self.limit:
            self.latch("oversize", self.start, start)
            return False
        self.payload.extend(encoded)
        return True

    def accept(self, scalar, projection):
        cr = self.pending_cr
        self.pending_cr = None
        if scalar == "\n":
            return self.emit("crlf" if cr is not None else "lf", projection)
        if cr is not None and not self.append("\r", cr):
            return self.terminal
        if scalar == "\r":
            self.pending_cr = self.scalar_start
        elif not self.append(scalar, self.scalar_start):
            return self.terminal

    def emit(self, ending, projection):
        raw = bytes(self.payload)
        item = ("record", raw, (self.start, self.cursor), ending)
        self.deliveries.append(item)
        self.payload.clear()
        self.start = self.cursor
        return item if projection == "lossless" else ("line", raw)

    def cancel(self, ticket):
        r = self.reservation
        if r is None or r.ticket != ticket or r.interrupted:
            return ("stale",)
        r.interrupted = True
        self.read_outcomes.append((ticket, r.alias, "cancelled"))
        return ("cancelled",)

    def stage(self, ticket, report):
        r = self.reservation
        if r is None or r.ticket != ticket or r.staging is not None:
            return ("stale",)
        r.staging = report
        return ("staged",)

    def acknowledge(self, ticket):
        r = self.reservation
        if r is None or r.ticket != ticket or r.staging is None or r.outcome is not None:
            return ("stale",)
        r.outcome = r.staging
        self.settle()
        return ("acknowledged",)

    def observe_cleanup(self, ticket):
        r = self.reservation
        if r is None or r.ticket != ticket or r.cleanup:
            return ("stale",)
        r.cleanup = True
        self.settle()
        return ("cleaned",)

    def settle(self):
        r = self.reservation
        if r.outcome is None or not r.cleanup:
            return
        kind, data = r.outcome
        if kind == "bytes":
            start, payload = data
            assert start == self.confirmed and not self.unread
            self.confirmed += len(payload)
            self.unread = payload
        elif kind == "uncertain":
            self.unavailable = True
        elif kind in ("eof", "reset"):
            self.source_end = kind
        else:
            assert kind == "zero"
        if not r.interrupted:
            self.read_outcomes.append((r.ticket, r.alias, kind))
        self.reservation = None

    def retire(self):
        assert self.reservation is None
        self.retired = True


@dataclass
class Alias:
    view: View
    name: str
    projection: str = "lossless"

    def next(self):
        return self.view.demand(self.name, self.projection)


@contextmanager
def fixture(limit=16, projection="lossless"):
    pipe = Pipe()
    view = View(limit)
    try:
        yield pipe, view, Alias(view, "first", projection), Alias(view, "second", projection)
    finally:
        pipe.close()


def settle(view, ticket, report):
    assert view.stage(ticket, report) == ("staged",)
    assert view.acknowledge(ticket) == ("acknowledged",)
    assert view.observe_cleanup(ticket) == ("cleaned",)


class Suspend(unittest.TestCase):
    def prefix(self, pipe, view, alias, data):
        self.assertEqual(alias.next(), ("pending", 1))
        pipe.send(data)
        settle(view, 1, pipe.transfer())
        self.assertEqual(alias.next(), ("pending", 2))

    def test_confirmed_zero_partial_utf8_resumes_without_replay(self):
        with fixture() as (pipe, view, first, second):
            self.prefix(pipe, view, first, b"a\xe2")
            self.assertEqual((view.cursor, view.payload, view.utf8.getstate()[0]), (2, b"a", b"\xe2"))
            self.assertEqual(second.next(), ("busy",))
            self.assertEqual(view.cancel(2), ("cancelled",))
            self.assertEqual(view.observe_cleanup(2), ("cleaned",))
            self.assertEqual(second.next(), ("busy",))  # cleanup alone
            self.assertEqual(view.stage(2, pipe.transfer()), ("staged",))  # EAGAIN
            self.assertEqual(view.acknowledge(2), ("acknowledged",))
            self.assertEqual((view.confirmed, pipe.transferred), (2, 2))
            self.assertEqual(second.next(), ("pending", 3))
            self.assertEqual(view.stage(2, ("bytes", (2, b"wrong"))), ("stale",))
            pipe.send(b"\x82\xac\n")
            settle(view, 3, pipe.transfer())
            self.assertEqual(second.next(), ("record", "a€".encode(), (0, 5), "lf"))
            self.assertEqual(view.read_outcomes, [(1, "first", "bytes"), (2, "first", "cancelled"), (3, "second", "bytes")])
            self.assertEqual(len(view.deliveries), 1)
            print("zero: carry e2 at cursor 2; cleanup alone busy; alias emitted a€ once")

    def test_confirmed_bytes_pending_cr_both_projections(self):
        for projection in ("logical", "lossless"):
            with self.subTest(projection=projection), fixture(2, projection) as (pipe, view, first, second):
                self.prefix(pipe, view, first, b"ab\r")
                self.assertEqual((view.payload, view.pending_cr, view.cursor), (b"ab", 2, 3))
                pipe.send(b"\nz\n")
                report = pipe.transfer()
                self.assertEqual(view.stage(2, report), ("staged",))
                self.assertEqual(view.cancel(2), ("cancelled",))
                self.assertEqual(view.acknowledge(2), ("acknowledged",))
                self.assertEqual(second.next(), ("busy",))  # progress alone
                self.assertEqual((view.cursor, view.confirmed, pipe.transferred), (3, 3, 6))
                self.assertEqual(view.observe_cleanup(2), ("cleaned",))
                expected = ("record", b"ab", (0, 4), "crlf") if projection == "lossless" else ("line", b"ab")
                self.assertEqual(second.next(), expected)
                self.assertEqual((view.cursor, view.unread, view.next_ticket), (4, b"z\n", 2))
                self.assertEqual(view.acknowledge(2), ("stale",))
                self.assertEqual(first.next(), ("record", b"z", (4, 6), "lf") if projection == "lossless" else ("line", b"z"))
                self.assertEqual(first.next(), ("pending", 3))
                settle(view, 3, ("reset", None))
                self.assertEqual(second.next(), ("upstream", 6, "reset"))
                replay = b"".join(payload + {"crlf": b"\r\n", "lf": b"\n"}[ending] for _, payload, _, ending in view.deliveries)
                self.assertEqual(replay, b"ab\r\nz\n")
                self.assertEqual(len(view.deliveries), 2)
                print(f"bytes {projection}: staged [3,6); CRLF advanced to 4; z LF retained, then reset at 6")

    def test_completion_first_has_one_outcome(self):
        with fixture() as (pipe, view, first, second):
            self.assertEqual(first.next(), ("pending", 1))
            pipe.send(b"x\n")
            settle(view, 1, pipe.transfer())
            self.assertEqual(view.cancel(1), ("stale",))
            self.assertEqual(second.next(), ("record", b"x", (0, 2), "lf"))
            self.assertEqual(view.read_outcomes, [(1, "first", "bytes")])

    def test_cancelled_lookahead_keeps_typed_faults_and_cursor(self):
        cases = [
            (b"ab\r", b"\xc3\xa9z", None, ("oversize", 0, 2), 5, b"z"),
            (b"ab\r", b"\xe2!z", None, ("malformed", 3), 5, b"z"),
            (b"ab\r\xe2", b"", "reset", ("upstream", 4, "reset"), 4, b""),
            (b"ab\r", b"", "eof", ("oversize", 0, 2), 3, b""),
            (b"ab\r\xe2", b"", "eof", ("truncated", 3, 4), 4, b""),
        ]
        for prefix, data, failure, expected, cursor, suffix in cases:
            with self.subTest(expected=expected), fixture(2) as (pipe, view, first, second):
                self.prefix(pipe, view, first, prefix)
                self.assertEqual(view.cancel(2), ("cancelled",))
                if failure == "eof":
                    pipe.finish()
                    report = pipe.transfer()
                elif failure:
                    report = (failure, None)
                else:
                    pipe.send(data)
                    report = pipe.transfer()
                settle(view, 2, report)
                self.assertEqual(second.next(), expected)
                self.assertEqual(first.next(), expected)
                self.assertEqual((view.cursor, view.unread, view.next_ticket), (cursor, suffix, 2))
                self.assertFalse(view.deliveries)
                print(f"lookahead: {expected!r}, cursor={cursor}, retained={suffix!r}")

    def test_uncertain_reports_cannot_choose_safe_retry(self):
        for prefix in (b"part", b"p\xe2", b"p\r"):
            for hidden_transfer in (False, True):
                with self.subTest(prefix=prefix, hidden_transfer=hidden_transfer), fixture() as (pipe, view, first, second):
                    self.prefix(pipe, view, first, prefix)
                    offset = len(prefix)
                    partial = (bytes(view.payload), view.pending_cr, view.utf8.getstate()[0])
                    self.assertEqual(view.cancel(2), ("cancelled",))
                    if hidden_transfer:
                        pipe.send(b"x")
                        self.assertEqual(pipe.transfer(), ("bytes", (offset, b"x")))
                    settle(view, 2, ("uncertain", None))
                    self.assertEqual(first.next(), ("uncertain",))
                    self.assertEqual(second.next(), ("uncertain",))
                    self.assertEqual((view.confirmed, view.cursor, view.next_ticket), (offset, offset, 2))
                    self.assertEqual((bytes(view.payload), view.pending_cr, view.utf8.getstate()[0]), partial)
                    self.assertEqual(view.deliveries, [])
                    self.assertEqual(view.stage(2, ("bytes", (offset, b"x"))), ("stale",))
                    # An independent caller observes the pipe after retiring the view.
                    # If the first read consumed x, the surviving pipe cannot replay it.
                    view.retire()
                    pipe.send(b"y" if hidden_transfer else b"xy")
                    expected = ("bytes", (offset + 1, b"y")) if hidden_transfer else ("bytes", (offset, b"xy"))
                    self.assertEqual(pipe.transfer(), expected)
                    self.assertEqual(first.next(), ("closed",))
                    print(f"uncertain: prefix={prefix!r}, hidden advance={hidden_transfer}, caller pipe still open")


class ActualSuspension(unittest.IsolatedAsyncioTestCase):
    async def test_cancel_readiness_wait_confirms_zero(self):
        with fixture() as (pipe, view, first, second):
            self.assertEqual(first.next(), ("pending", 1))
            entered, cleaned = asyncio.Event(), asyncio.Event()
            loop = asyncio.get_running_loop()
            ready = loop.create_future()

            async def read():
                loop.add_reader(pipe.reader, lambda: ready.done() or ready.set_result(None))
                try:
                    entered.set()
                    await ready
                    return pipe.transfer()
                finally:
                    loop.remove_reader(pipe.reader)
                    cleaned.set()

            task = asyncio.create_task(read())
            await entered.wait()
            self.assertFalse(task.done())
            self.assertEqual(view.cancel(1), ("cancelled",))
            task.cancel()
            with self.assertRaises(asyncio.CancelledError):
                await task
            await cleaned.wait()
            view.observe_cleanup(1)
            self.assertEqual(second.next(), ("busy",))
            self.assertEqual(pipe.transferred, 0)
            # This provider has one reader; only the code past readiness reads.
            view.stage(1, ("zero", None))
            view.acknowledge(1)
            self.assertEqual(second.next(), ("pending", 2))
            pipe.send(b"x\n")
            settle(view, 2, pipe.transfer())
            self.assertEqual(second.next(), ("record", b"x", (0, 2), "lf"))
            print("async zero: cancelled actual readiness wait; cleanup observed; caller pipe still usable")

    async def test_cancel_after_syscall_before_delivery(self):
        with fixture() as (pipe, view, first, second):
            self.assertEqual(first.next(), ("pending", 1))
            transferred, cleaned = asyncio.Event(), asyncio.Event()
            deliver = asyncio.Event()

            async def read():
                try:
                    view.stage(1, pipe.transfer())
                    transferred.set()
                    await deliver.wait()
                finally:
                    cleaned.set()

            pipe.send(b"x\ny")
            task = asyncio.create_task(read())
            await transferred.wait()
            self.assertFalse(task.done())
            self.assertEqual((view.cursor, pipe.transferred), (0, 3))
            self.assertEqual(view.cancel(1), ("cancelled",))
            task.cancel()
            with self.assertRaises(asyncio.CancelledError):
                await task
            view.acknowledge(1)
            self.assertEqual(second.next(), ("busy",))
            await cleaned.wait()
            view.observe_cleanup(1)
            self.assertEqual(second.next(), ("record", b"x", (0, 2), "lf"))
            self.assertEqual((view.unread, view.next_ticket), (b"y", 1))
            print("async bytes: cancelled parked delivery after transfer; ledger preserved 3 bytes")


if __name__ == "__main__":
    unittest.main(verbosity=2)

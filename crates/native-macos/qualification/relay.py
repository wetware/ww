"""Private two-stream qualification relay. No VM selection or implicit fallback."""

import asyncio as aio
import ctypes
import errno
import json
import os
import socket
import subprocess
import tempfile
import time
from contextlib import ExitStack
from pathlib import Path

from capture import Capture


def memory(pid):
    # Darwin sys/resource.h, rusage_info_v0, ri_phys_footprint after 16+7*8 bytes
    info = (ctypes.c_uint64 * 12)()
    rc = ctypes.CDLL(None, use_errno=True).proc_pid_rusage(pid, 0, ctypes.byref(info))
    return {"error": ctypes.get_errno()} if rc else info[9]


ORDER = [
    ("ready", ""),
    ("busy", ""),
    ("idle", ""),
    ("draining", "requested"),
    ("stopped", "guest"),
]


async def reap(proc):
    if proc is None or proc.returncode is not None:
        return
    try:
        proc.terminate()
        await aio.wait_for(proc.wait(), 19)
    except ProcessLookupError:
        await proc.wait()
    except TimeoutError:
        try:
            proc.kill()
        except ProcessLookupError:
            pass
        await proc.wait()


async def run(launcher, host, env, evidence, *, deadline=140, observe_helpers=None):
    """Run a single case with caller-verified argv. Paths must be absolute.
    Appends --rpc-fd. Never use a previous output directory or an old guest.
    """
    evidence.mkdir(mode=0o700)
    vm = test = None
    baseline = observe_helpers() if observe_helpers else set()
    record = dict(commands=[], events=[], faults=[], qualified=False)
    record.update(
        baseline=sorted(baseline), timeline=[], eof=[], rpc_bytes={}, chunks=[]
    )
    start = time.monotonic_ns()

    def mark(event):
        record["timeline"].append([event, (time.monotonic_ns() - start) / 1e6])

    tasks = []
    meter = reader = None

    def elapsed():
        return (time.monotonic_ns() - start) / 1e6

    def publish():
        (evidence / "pids").write_text(
            " ".join(
                str(record.get(name + "_pid", 0))
                for name in ("helper", "launcher", "host")
            )
        )

    async def console_lines():
        with (evidence / "guest-times.jsonl").open("x") as out:
            while line := await vm.stderr.readline():
                stamp = elapsed()
                console.write(line)
                out.write(
                    json.dumps([stamp, line.decode("utf8", "replace").strip()]) + "\n"
                )

    async def monitor():
        with (evidence / "physical.csv").open("x") as out:
            out.write("ms,helper,launcher,host,relay\n")
            while True:
                vals = []
                for pid in (
                    record.get("helper_pid"),
                    vm.pid,
                    record.get("host_pid"),
                    os.getpid(),
                ):
                    n = memory(pid) if pid else 0
                    vals.append(n if isinstance(n, int) else -1)
                out.write(",".join(map(str, [elapsed(), *vals])) + "\n")
                if (
                    vals[0] > 7 * 1024**3
                    or vals[2] > 1024**3
                    or sum(vals) > 8 * 1024**3
                ):
                    fault("physical footprint limit")
                    vm.stdin.close()
                    return
                await aio.sleep(0.005)

    with ExitStack() as stack:
        journal = stack.enter_context(
            (evidence / "launcher.jsonl").open("xb", buffering=0)
        )
        console = stack.enter_context((evidence / "guest.log").open("xb"))
        output = stack.enter_context((evidence / "host.log").open("xb"))
        peer, inherited = socket.socketpair()
        stack.enter_context(peer)
        stack.enter_context(inherited)
        peer.setblocking(False)
        loop = aio.get_running_loop()

        def fault(message):
            record["faults"].append(message)

        async def event():
            raw = await vm.stdout.readline()
            if raw:
                journal.write(raw)
                try:
                    name = json.loads(raw)["event"]
                except (KeyError, ValueError, TypeError):
                    name = "invalid"
                mark(name)
                if name in ("ready", "idle") and "helper_pid" in record:
                    record.setdefault("physical_bytes", {})[name] = {
                        "launcher": memory(vm.pid),
                        "helper": memory(record["helper_pid"]),
                    }
            return raw

        async def accept(listener):
            conn, _ = await loop.sock_accept(listener)
            listener.close()
            stack.enter_context(conn)
            conn.setblocking(False)
            return conn

        async def pump(src, dst, label):
            record["rpc_bytes"][label] = 0
            try:
                with Capture(evidence, label) as trace:
                    while data := await loop.sock_recv(src, 65536):
                        trace.write(data)
                        record["rpc_bytes"][label] += len(data)
                        record["chunks"].append(
                            [label, len(data), (time.monotonic_ns() - start) / 1e6]
                        )
                        await loop.sock_sendall(dst, data)
                mark(label + "_eof")
                record["eof"].append(label)
            except OSError as exc:
                fault(f"{label} RPC: {exc}")
            finally:
                if "Q" not in record["commands"]:
                    fault(f"{label} RPC ended before Q")
                try:
                    dst.shutdown(socket.SHUT_WR)
                except OSError as exc:
                    # No more writes after both endpoints closed. Preserve syscall evidence.
                    record.setdefault("shutdown_errors", []).append([label, str(exc)])
                    if "Q" not in record["commands"] or exc.errno != errno.ENOTCONN:
                        fault(f"{label} shutdown: {exc}")

        async def rpc(listener):
            conn = await accept(listener)
            record["rpc"] = True
            async with aio.TaskGroup() as group:
                group.create_task(pump(conn, peer, "host"))
                group.create_task(pump(peer, conn, "guest"))

        async def commands(control):
            try:
                while byte := await loop.sock_recv(control, 1):
                    sent = record["commands"]
                    if (
                        len(sent) >= 4
                        or byte != b"RBIQ"[len(sent) : len(sent) + 1]
                        or len(record["events"]) != len(sent)
                    ):
                        fault("out-of-order control byte")
                    sent.append(byte.decode("ascii", "replace"))
                    mark(sent[-1])
                    if byte == b"I":
                        if env.get("WW_TEST_NATIVE_CASE") in (
                            "forced-io",
                            "caller-gone",
                        ):
                            await aio.sleep(0.100)
                        mark("forward_I")
                    vm.stdin.write(byte)
                    await vm.stdin.drain()
                    if byte == b"Q":
                        return
                fault("control EOF before Q")
            except OSError as exc:
                fault(f"control: {exc}")
            finally:
                if "Q" not in record["commands"]:
                    vm.stdin.close()

        control_conn = []

        async def control(listener):
            conn = await accept(listener)
            control_conn.append(conn)
            commands_task = aio.create_task(commands(conn))
            tasks.append(commands_task)
            while raw := await event():
                # Forward even unexpected transitions and failure lines verbatim.
                await loop.sock_sendall(conn, raw)
                try:
                    obj = json.loads(raw)
                    if not raw.endswith(b"\n") or obj.get("event") == "exited":
                        fault("invalid launcher record")
                    record["events"].append((obj.get("event"), obj.get("reason")))
                except (ValueError, AttributeError):
                    fault("malformed launcher record")
            code = await vm.wait()
            mark("launcher_wait")
            record["launcher_exit"] = code
            final = b'{"event":"exited","code":%d}\n' % code
            await loop.sock_sendall(conn, final)
            record["relay_event"] = json.loads(final)
            conn.shutdown(socket.SHUT_WR)

        complete = False
        try:
            async with aio.timeout(deadline):
                vm = await aio.create_subprocess_exec(
                    *launcher,
                    "--rpc-fd",
                    str(inherited.fileno()),
                    pass_fds=(inherited.fileno(),),
                    stdin=aio.subprocess.PIPE,
                    stdout=aio.subprocess.PIPE,
                    stderr=aio.subprocess.PIPE,
                )
                inherited.close()
                record["launcher_pid"] = vm.pid
                publish()
                reader = aio.create_task(console_lines())
                meter = aio.create_task(monitor())
                for expected in ("starting", "started", "connected"):
                    raw = await event()
                    if not raw or json.loads(raw)["event"] != expected:
                        raise RuntimeError(
                            f"launcher did not reach {expected}: {raw!r}"
                        )
                if observe_helpers:
                    (pid,) = observe_helpers() - baseline
                    record["helper_pid"] = pid
                    publish()
                private = Path(
                    stack.enter_context(
                        tempfile.TemporaryDirectory(
                            dir="/private/tmp"
                            if os.uname().sysname == "Darwin"
                            else None
                        )
                    )
                )
                paths = {}
                for name, service in [
                    ("WW_TEST_NATIVE_SOCKET", rpc),
                    ("WW_TEST_NATIVE_CONTROL", control),
                ]:
                    path = str(private / ("rpc" if service == rpc else "ctrl"))
                    listener = stack.enter_context(socket.socket(socket.AF_UNIX))
                    listener.bind(path)
                    listener.listen(1)
                    listener.setblocking(False)
                    paths[name] = path
                    tasks.append(aio.create_task(service(listener)))
                mark("host_exec")
                test = await aio.create_subprocess_exec(
                    *host,
                    env={**os.environ, **env, **paths},
                    stdin=aio.subprocess.DEVNULL,
                    stdout=output,
                    stderr=aio.subprocess.STDOUT,
                )
                record["host_pid"] = test.pid
                publish()
                # The two RPC directions may end before or after the draining line.
                # Neither direction owns control, which survives through wait().
                rpc_task, control_task = tasks
                await control_task
                record["host_exit"] = await test.wait()
                mark("host_wait")
                await reader
                await rpc_task
                await tasks[-1]
                if record["commands"] != list("RBIQ") or record["events"] != ORDER:
                    fault("incomplete or unexpected transition sequence")
                if record["launcher_exit"] or record["host_exit"]:
                    fault("nonzero exit")
                if sorted(record["eof"]) != ["guest", "host"]:
                    fault("incomplete RPC")
                if await loop.sock_recv(control_conn[0], 1):
                    fault("unexpected trailing control bytes")
                else:
                    mark("control_eof")
                    complete = True
        except aio.CancelledError:
            fault("cancelled")
            raise
        except Exception as exc:
            fault(repr(exc))
        finally:
            for task in tasks:
                task.cancel()
            await aio.gather(*tasks, return_exceptions=True)
            if vm:
                vm.stdin.close()
            peer.close()
            await aio.gather(reap(vm), reap(test))
            for aux in [meter, reader]:
                if aux:
                    if not aux.done():
                        aux.cancel()
                    results = await aio.gather(aux, return_exceptions=True)
                    if isinstance(results[0], Exception):
                        fault(repr(results[0]))
            if vm:
                record["launcher_exit"] = vm.returncode
            if test:
                record["host_exit"] = test.returncode
            if observe_helpers:
                try:
                    for _ in range(100):
                        now = observe_helpers()
                        record["final_helpers"] = sorted(now)
                        if now == baseline and "helper_pid" in record:
                            try:
                                os.kill(record["helper_pid"], 0)
                            except ProcessLookupError:
                                record["helper_released"] = True
                                mark("helper_absent")
                                break
                        await aio.sleep(0.02)
                    else:
                        fault("helper release unconfirmed")
                except Exception as exc:
                    fault(repr(exc))
            if observe_helpers and not record.get("helper_released"):
                fault("missing helper evidence")
            record["qualified"] = complete and not record["faults"]
            (evidence / "result.json").write_text(json.dumps(record, indent=2) + "\n")
    return record


def helpers():
    rows = subprocess.check_output(
        ["ps", "-axo", "pid,comm"], text=True, timeout=3
    ).splitlines()
    return {
        int(row.split()[0])
        for row in rows
        if "Virtualization.VirtualMachine.xpc" in row
    }

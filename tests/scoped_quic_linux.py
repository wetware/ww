"""Drive the Linux scoped QUIC Host test in private veth namespaces. See doc/scoped-quic.md."""

import argparse
import re
import signal
import subprocess as sp
import time
from contextlib import ExitStack
from pathlib import Path

TEST = "host::scoped_quic::tests::overlap::linux_veth"
REMOTE = "10.77.0.9"
MOVED = "10.77.0.3"


def docker(*args):
    return sp.check_output(["docker", *args], text=True, timeout=15).strip()


def run(node, *args):
    return docker("exec", node, *args)


def expect(process, marker):
    for line in process.stdout:
        print(line.rstrip(), flush=True)
        if marker in line:
            return line.split()[-1]
    raise RuntimeError(f"probe exited before {marker}, status {process.wait()}")


def reply(process, message):
    process.stdin.write(message + "\n")
    process.stdin.flush()


def packets(node):
    # [service UDP, stalled1 UDP, stalled2 UDP, fallback TCP SYN, quiet UDP, UDP from MOVED]
    stats = run(node, "tc", "-s", "filter", "show", "dev", "eth0", "ingress")
    values = [int(x) for x in re.findall(r"Sent \d+ bytes (\d+) pkt", stats)]
    assert len(values) == 6, stats
    return values


def counts(node):
    values = packets(node)
    print("packets [service, stalled1, stalled2, tcp_syn, quiet, from_moved]", values)
    return values


def leak(values):
    # Established connections to B use B's own source address. Ignore service UDP,
    # which also carries their ordinary Identify and keep-alive traffic.
    return values[1:]


def qualify(stack, binary, image):
    def container(*args):
        node = docker(
            "run", "-d", "--pull=never", "--network=none", "--cap-drop=ALL",
            "--cap-add=NET_ADMIN", "-v", f"{binary}:/probe:ro", *args,
            "--entrypoint=sh", image, "-c", "echo $$; exec sleep 150",
        )
        stack.callback(docker, "rm", "-f", node)
        run(node, "ip", "link", "set", "lo", "up")
        return node

    def launch(node, role):
        process = sp.Popen(
            ["docker", "exec", "-i", "--user=65534:65534", "-e",
             f"WW_SCOPED_QUIC_ROLE={role}", node, "/probe", "--exact", TEST,
             "--ignored", "--nocapture"],
            stdin=sp.PIPE, stdout=sp.PIPE, text=True,
        )
        workers.append(process)
        return process

    workers = []
    stack.callback(lambda: [p.wait(timeout=10) for p in workers])
    hub = container()

    def ip(*args):
        return run(hub, "ip", *args)

    def address(dev, source, metric):
        ip("addr", "add", source + "/24", "dev", dev, "noprefixroute")
        ip("route", "add", "10.77.0.0/24", "dev", dev, "metric", metric, "src", source)

    def endpoint(dev, source, metric, index=None):
        node = container("--pid=container:" + hub)
        pid = docker("logs", node)
        assert pid.isdecimal() and int(pid) > 1, pid
        reuse = ["index", index] if index else []
        ip("link", "add", dev, *reuse, "type", "veth", "peer", "name", "eth0", "netns", pid)
        ip("link", "set", dev, "up")
        address(dev, source, metric)
        run(node, "ip", "link", "set", "eth0", "up")
        run(node, "ip", "addr", "add", REMOTE + "/24", "dev", "eth0")
        run(node, "tc", "qdisc", "add", "dev", "eth0", "clsact")
        filters = [
            ("1", ["ip_proto", "udp", "dst_port", "43144"], "pass"),
            ("2", ["ip_proto", "udp", "dst_port", "43145"], "drop"),
            ("3", ["ip_proto", "udp", "dst_port", "43146"], "drop"),
            ("4", ["ip_proto", "tcp", "dst_port", "43147", "tcp_flags", "0x02/0x12"], "pass"),
            ("5", ["ip_proto", "udp", "dst_port", "43148"], "drop"),
            ("6", ["ip_proto", "udp", "src_ip", MOVED], "pass"),
        ]
        for pref, match, action in filters:
            run(node, "tc", "filter", "add", "dev", "eth0", "ingress", "protocol", "ip",
                "pref", pref, "flower", *match, "action", action)
        peer = launch(node, "peer")
        return node, peer, expect(peer, "READY ")

    a, left, pa = endpoint("patha", "10.77.0.1", "200")
    b, right, pb = endpoint("pathb", "10.77.0.2", "10")
    index = ip("-o", "link", "show", "patha").split(":")[0]
    assert "pathb" in ip("route", "get", REMOTE)
    client = launch(hub, "hub")
    expect(client, "STEP peer-a")
    reply(client, pa)
    expect(client, "STEP peer-b")
    reply(client, pb)
    expect(client, "STEP replace")
    ip("addr", "del", "10.77.0.1/24", "dev", "patha")
    address("patha", MOVED, "200")
    reply(client, "replaced")
    expect(client, "STEP delete")
    deadline = time.time() + 2
    while packets(a)[1] == 0 or packets(a)[2] == 0:
        assert time.time() < deadline, "pending scoped QUIC attempts sent no Initial"
        time.sleep(0.02)
    counts(a)
    before = counts(b)
    ip("link", "del", "patha")
    ip("addr", "add", MOVED + "/32", "dev", "pathb")
    assert "pathb" in ip("route", "get", REMOTE, "from", MOVED)
    reply(client, "deleted")
    expect(client, "STEP retired")
    time.sleep(0.25)
    assert leak(counts(b)) == leak(before), "retired attempt reached B"
    reply(client, "released")
    expect(client, "STEP control")
    assert leak(counts(b)) == leak(before), "unrelated traffic changed on B"
    reply(client, "go")
    expect(client, "STEP reuse")
    deadline = time.time() + 2
    while packets(b)[0] <= before[0] or packets(b)[5] <= before[5]:
        assert time.time() < deadline, "source-only control did not reach B"
        time.sleep(0.02)
    after_control = counts(b)
    ip("addr", "del", MOVED + "/32", "dev", "pathb")
    c, _, pc = endpoint("patha", MOVED, "200", index)
    reply(client, pc)
    expect(client, "STEP stale")
    assert counts(c) == [0, 0, 0, 0, 0, 0], "stale token reached C"
    reply(client, "fresh")
    expect(client, "STEP quic")
    assert counts(c)[3] == 0, "QUIC preference dialed TCP"
    assert counts(c)[0] > 0, "QUIC preference dialed no QUIC"
    reply(client, "tcp")
    expect(client, "STEP fallback")
    assert leak(counts(b)) == leak(after_control), "TCP fallback left the selected interface"
    assert counts(c)[3] > 0, "TCP fallback sent no SYN to the selected interface"
    assert counts(c)[4] > 0, "TCP fallback sent no QUIC probation packets"
    reply(client, "checked")
    expect(client, "PASS overlap")
    assert client.wait(timeout=10) == 0


def expired(*_):
    raise TimeoutError("overlap qualification timed out")


if __name__ == "__main__":
    if not __debug__:
        raise RuntimeError("Python assertions must be enabled")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("image")
    args = parser.parse_args()
    signal.signal(signal.SIGALRM, expired)
    with ExitStack() as stack:
        signal.alarm(120)
        try:
            qualify(stack, args.binary.resolve(strict=True), args.image)
        finally:
            signal.alarm(0)
    print("PASS scoped QUIC retirement, independent peers, interface index reuse and TCP fallback isolation")

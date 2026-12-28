"""Drive the Linux stock-QUIC discovery routing test in private veth namespaces.

See doc/discovery-transport.md. Records that R3 stock libp2p QUIC uses OS
routing (accepted R3 behavior) rather than pinning to the interface hint's
link; expected PeerID verification rejects the wrong peer, and pending
handshakes cannot be aborted by generation retirement (accepted stock
limitation).
"""

import argparse
import re
import signal
import subprocess as sp
import time
from contextlib import ExitStack
from pathlib import Path

TEST = "host::discovery::tests::overlap::linux_veth"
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


def counts(node):
    # udp/43144 service, udp/43145 dropped quiet, udp/43146 probe.
    stats = run(node, "tc", "-s", "filter", "show", "dev", "eth0", "ingress")
    values = [int(x) for x in re.findall(r"Sent \d+ bytes (\d+) pkt", stats)]
    assert len(values) == 3, stats
    print("UDP packets [service, quiet, probe]", values)
    return values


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
             f"WW_DISCOVERY_QUIC_ROLE={role}", node, "/probe", "--exact", TEST,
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

    def address(dev, source, metric, add_route=True):
        ip("addr", "add", source + "/24", "dev", dev, "noprefixroute")
        if add_route:
            ip("route", "add", "10.77.0.0/24", "dev", dev, "metric", metric, "src", source)

    def endpoint(dev, source, metric, index=None, add_route=True):
        node = container("--pid=container:" + hub)
        pid = docker("logs", node)
        assert pid.isdecimal() and int(pid) > 1, pid
        reuse = ["index", index] if index else []
        ip("link", "add", dev, *reuse, "type", "veth", "peer", "name", "eth0", "netns", pid)
        ip("link", "set", dev, "up")
        address(dev, source, metric, add_route)
        run(node, "ip", "link", "set", "eth0", "up")
        run(node, "ip", "addr", "add", REMOTE + "/24", "dev", "eth0")
        run(node, "tc", "qdisc", "add", "dev", "eth0", "clsact")
        for pref, (port, action) in enumerate(
            [("43144", "pass"), ("43145", "drop"), ("43146", "pass")], 1
        ):
            run(node, "tc", "filter", "add", "dev", "eth0", "ingress", "protocol", "ip",
                "pref", str(pref), "flower", "ip_proto", "udp", "dst_port", port,
                "action", action)
        peer = launch(node, "peer")
        return node, peer, expect(peer, "READY ")

    def prefer(dev, source, metric):
        ip("route", "replace", "10.77.0.0/24", "dev", dev, "metric", str(metric), "src", source)

    a, left, pa = endpoint("patha", "10.77.0.1", "200")
    b, right, pb = endpoint("pathb", "10.77.0.2", "10")
    index = ip("-o", "link", "show", "patha").split(":")[0]
    assert "pathb" in ip("route", "get", REMOTE)
    client = launch(hub, "hub")
    expect(client, "STEP peer-a")
    reply(client, pa)
    expect(client, "STEP peer-b")
    reply(client, pb)

    # OS route prefers pathb: a patha generation hint for peer A reaches B's
    # overlap address and is rejected by expected PeerID verification. The
    # driver records that B received the packets while A received none.
    expect(client, "STEP wrong-peer")
    assert "pathb" in ip("route", "get", REMOTE)
    assert counts(a)[0] == 0, counts(a)
    assert counts(b)[0] > 0, counts(b)
    prefer("patha", "10.77.0.1", "10")
    prefer("pathb", "10.77.0.2", "200")
    assert "patha" in ip("route", "get", REMOTE)
    reply(client, "routed")

    # With OS route preferring patha, the same generation reaches peer A.
    expect(client, "STEP via-a")
    assert counts(a)[0] > 0, counts(a)
    assert counts(b)[2] == 0, counts(b)
    reply(client, "ok")

    # Hub retired the old generation and rejected its stale probe before this
    # barrier; now replace A's source address on the same interface index.
    expect(client, "STEP replace")
    assert counts(a)[2] == 0 and counts(b)[2] == 0, (counts(a), counts(b))
    ip("addr", "del", "10.77.0.1/24", "dev", "patha")
    ip("addr", "add", MOVED + "/24", "dev", "patha", "noprefixroute")
    prefer("patha", MOVED, "10")
    reply(client, "replaced")

    expect(client, "STEP via-replace")
    assert counts(a)[0] > 0, counts(a)
    # Delete patha and move A's old address to pathb. The OS route now selects B.
    ip("link", "del", "patha")
    ip("addr", "add", MOVED + "/32", "dev", "pathb")
    assert "pathb" in ip("route", "get", REMOTE, "from", MOVED)
    before_reuse_b = counts(b)
    reply(client, "deleted")

    expect(client, "STEP stale-delete")
    assert counts(b)[2] == 0, counts(b)
    reply(client, "via-b")

    expect(client, "STEP via-b")
    assert counts(b)[0] > before_reuse_b[0], (before_reuse_b, counts(b))
    assert counts(b)[2] == 0, counts(b)
    reply(client, "reuse")

    # Reuse patha's index and moved address for peer C.
    expect(client, "STEP reuse")
    ip("addr", "del", MOVED + "/32", "dev", "pathb")
    c, _, pc = endpoint("patha", MOVED, "200", index, add_route=False)
    prefer("patha", MOVED, "10")
    assert "patha" in ip("route", "get", REMOTE)
    reply(client, pc)

    expect(client, "STEP stale-reuse")
    # Earlier established connections may have been rerouted to C and emit
    # stock keepalive/identify traffic on the service port; only the retired
    # generation's probe destination must remain untouched.
    assert counts(c)[2] == 0, counts(c)
    reply(client, "fresh")

    expect(client, "STEP via-c")
    assert counts(c)[0] > 0, counts(c)
    assert counts(c)[2] == 0, counts(c)
    reply(client, "cancel")

    expect(client, "STEP quiet-sent")
    deadline = time.time() + 3
    while counts(c)[1] == 0:
        assert time.time() < deadline, "quiet destination received no QUIC packet"
        time.sleep(0.02)
    reply(client, "quiet-seen")

    expect(client, "STEP cancel")
    quiet_before = counts(c)[1]
    assert quiet_before > 0, counts(c)
    reply(client, "hold")

    # Retiring the generation cannot abort the stock QUIC handshake already
    # in flight; the dropped destination records continuing retransmissions.
    expect(client, "STEP retransmit")
    deadline = time.time() + 6
    while counts(c)[1] <= quiet_before:
        assert time.time() < deadline, (quiet_before, counts(c))
        time.sleep(0.02)
    assert counts(c)[1] > quiet_before, (quiet_before, counts(c))
    reply(client, "done")
    expect(client, "PASS overlap")
    assert client.wait(timeout=10) == 0


def expired(*_):
    raise TimeoutError("discovery stock-QUIC overlap qualification timed out")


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
    print("PASS stock QUIC OS-routing, overlapping peers, address/index reuse and cancellation limitation")

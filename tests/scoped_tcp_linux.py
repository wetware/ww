"""Drive the Linux Host unit test in private veth namespaces. See doc/scoped-tcp.md."""

import argparse
import re
import signal
import subprocess as sp
from contextlib import ExitStack
from pathlib import Path

TEST = "host::scoped_tcp::tests::overlap::linux_veth"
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
    # Count SYNs on each port and all remaining TCP from A's moved address.
    stats = run(node, "tc", "-s", "filter", "show", "dev", "eth0", "ingress")
    values = [int(x) for x in re.findall(r"Sent \d+ bytes (\d+) pkt", stats)]
    assert len(values) == 4, stats
    print("SYNs [service, stalled, noise] and other TCP from moved source", values)
    return values


def qualify(stack, binary, image):
    def container(*args):
        # The endpoints share only the hub's private PID namespace so ip can
        # place each veth peer in its target network namespace by PID.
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
             f"WW_SCOPED_TCP_ROLE={role}", node, "/probe", "--exact", TEST,
             "--ignored", "--nocapture"],
            stdin=sp.PIPE, stdout=sp.PIPE, text=True,
        )
        workers.append(process)
        return process

    workers = []
    # Reap exec children after their containers stop.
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
        for pref, port in enumerate(["43144", "43145", "43146", None], 1):
            match = ["dst_port", port, "tcp_flags", "0x02/0x12"] if port else ["src_ip", MOVED]
            run(node, "tc", "filter", "add", "dev", "eth0", "ingress", "protocol", "ip",
                "pref", str(pref), "flower", "ip_proto", "tcp", *match,
                "action", "drop" if port == "43145" else "pass")
        peer = launch(node, "peer")
        return node, peer, expect(peer, "READY ")

    def held():
        sockets = run(hub, "ss", "-nt", "state", "established")
        lines = [line for line in sockets.splitlines() if line.endswith(":43146")]
        print("Noise sockets", lines)
        return sorted(re.search(r"%(path[ab]):", line)[1] for line in lines)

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
    expect(left, "STEP held")
    expect(right, "STEP held")
    assert held() == ["patha", "pathb"]
    syn = run(hub, "ss", "-nt", "state", "syn-sent")
    print(syn)
    assert MOVED + "%patha:" in syn and ":43145" in syn
    assert counts(a)[1] > 0
    before = counts(b)
    assert before[0] >= 2 and before[1:] == [0, 1, 0]
    ip("link", "del", "patha")
    ip("addr", "add", MOVED + "/32", "dev", "pathb")
    assert "pathb" in ip("route", "get", REMOTE, "from", MOVED)
    reply(client, "deleted")
    expect(client, "STEP retired")
    assert ":43145" not in run(hub, "ss", "-nt", "state", "syn-sent")
    assert held() == ["pathb"] and counts(b) == before
    reply(right, "release")
    reply(client, "released")
    expect(client, "STEP control")
    assert counts(b) == before
    reply(client, "go")
    expect(client, "STEP reuse")
    control = counts(b)
    assert control[0] > before[0] and control[3] > 0
    ip("addr", "del", MOVED + "/32", "dev", "pathb")
    c, _, pc = endpoint("patha", MOVED, "200", index)
    reply(client, pc)
    expect(client, "STEP stale")
    assert counts(c) == [0, 0, 0, 0]
    reply(client, "fresh")
    expect(client, "PASS overlap")
    assert client.wait(timeout=10) == 0 and counts(c)[0] > 0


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
    print("PASS scoped TCP retirement, independent B and interface index reuse")

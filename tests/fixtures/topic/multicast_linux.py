"""Drive the ignored P3 multicast test on private veth links. See multicast.md."""

import argparse
import signal
import subprocess as sp
from contextlib import ExitStack
from pathlib import Path

TEST = "datagram::tests::multicast::linux::overlap"
REMOTE = "192.0.2.22"
GROUP = "228.8.8.8"
PORT = 8822

# Runs unprivileged in the peer's network namespace. An independent recvmsg
# observer checks actual packets, including ancillary destination and TTL.
PEER = r"""
import socket as s, struct, sys
ip, group, port = sys.argv[1:]
port = int(port)
destination = (group, port)
addr = s.inet_aton(ip)
index = s.if_nametoindex("eth0")
pktinfo, recvttl = 8, 12  # Linux IP_PKTINFO and IP_RECVTTL
rx = s.socket(s.AF_INET, s.SOCK_DGRAM)
rx.bind(("", port))
rx.setsockopt(s.IPPROTO_IP, s.IP_ADD_MEMBERSHIP, s.inet_aton(group) + addr)
rx.setsockopt(s.IPPROTO_IP, pktinfo, 1)
rx.setsockopt(s.IPPROTO_IP, recvttl, 1)
rx.settimeout(8)
tx = []
for p in (49001, 49002):
    sock = s.socket(s.AF_INET, s.SOCK_DGRAM)
    sock.bind((ip, p))
    sock.setsockopt(s.IPPROTO_IP, s.IP_MULTICAST_IF, addr)
    sock.setsockopt(s.IPPROTO_IP, s.IP_MULTICAST_TTL, 1)
    sock.setsockopt(s.IPPROTO_IP, s.IP_MULTICAST_LOOP, 0)
    tx.append(sock)
print("READY")
for line in sys.stdin:
    command, *args = line.split()
    if command == "expect":
        source, source_port, payload = args
        data, control, flags, src = rx.recvmsg(256, 256)
        assert not flags and src == (source, int(source_port)) and data == payload.encode(), (src, data)
        fields = {k:v for level,k,v in control if level == s.IPPROTO_IP}
        incoming, _, dst = struct.unpack("=I4s4s", fields[pktinfo])
        ttl, = struct.unpack("=i", fields[s.IP_TTL])
        assert incoming == index and s.inet_ntoa(dst) == group and ttl == 1
        print("WIRE", src, destination, "ifindex", incoming, "ttl", ttl, data)
    elif command == "empty":
        rx.setblocking(False)
        try:
            raise AssertionError(rx.recvfrom(256))
        except BlockingIOError:
            pass
        finally:
            rx.settimeout(8)
    elif command == "noise":
        tx[0].sendto(b"unrelated", ("239.1.2.4", port))
        tx[0].sendto(b"wrong port", (group, port+1))
        tx[0].sendto(b"unicast", ("192.0.2.1", port))
        tx[0].sendto(b"x"*97, destination)
    else:
        assert command == "send"
        seq = int(args[0])
        data = bytes([seq]) + struct.pack("!H", 43144) + b"\x12\x20" + bytes([1])*32
        tx[int(seq == 6)].sendto(data, destination)
    print("OK")
"""


def docker(*args):
    return sp.check_output(["docker", *args], text=True, timeout=15).strip()


def expect(process, marker):
    lines = []
    for line in process.stdout:
        if line.strip() != "OK":
            print(line.rstrip(), flush=True)
        if line.strip() == marker:
            return lines
        lines.append(line)
    raise RuntimeError(f"exited before {marker}, status {process.wait()}")


def send(process, message):
    process.stdin.write(message + "\n")
    process.stdin.flush()


def qualify(stack, args):
    processes = []
    stack.callback(lambda: [p.wait(timeout=10) for p in processes])

    def container(*extra):
        node = docker(
            "run", "-d", "--network=none", "--pull=never", "--cap-drop=ALL",
            "--cap-add=NET_ADMIN", *extra, "--entrypoint=sh", args.image,
            "-c", "echo $$; exec sleep 160",
        )
        stack.callback(docker, "rm", "-f", node)
        docker("exec", node, "ip", "link", "set", "lo", "up")
        return node

    hub = container("-v", f"{args.binary.resolve(strict=True)}:/probe:ro",
                    "-v", f"{args.wasm.resolve(strict=True)}:/cell.wasm:ro")

    def launch(node, *command):
        process = sp.Popen(
            ["docker", "exec", "-i", "--user=65534:65534", node, *command],
            stdin=sp.PIPE, stdout=sp.PIPE, text=True,
        )
        processes.append(process)
        return process

    def ip(*params):
        return docker("exec", hub, "ip", *params)

    def address(dev, source, metric):
        ip("addr", "add", source + "/24", "dev", dev, "noprefixroute")
        ip("route", "add", "192.0.2.0/24", "dev", dev, "metric", metric, "src", source)

    def link(dev, source, metric, index=None):
        node = container("--pid=container:" + hub)
        pid = docker("logs", node)
        assert pid.isdecimal() and int(pid) > 1
        reuse = ["index", index] if index else []
        ip("link", "add", dev, *reuse, "type", "veth", "peer", "name", "eth0", "netns", pid)
        ip("link", "set", dev, "up")
        address(dev, source, metric)
        docker("exec", node, "ip", "link", "set", "eth0", "up")
        docker("exec", node, "ip", "addr", "add", REMOTE + "/24", "dev", "eth0")
        observer = docker("run", "-d", "--network=container:" + node, "--pull=never",
                          "--cap-drop=ALL", "--user=65534:65534", args.python, "sleep", "150")
        stack.callback(docker, "rm", "-f", observer)
        peer = launch(observer, "python3", "-u", "-c", PEER, REMOTE, GROUP, str(PORT))
        expect(peer, "READY")
        return peer

    sources = {}

    def peer(process, command):
        if command.startswith("expect "):
            _, source, payload = command.split()
            command = f"expect {source} {sources[source]} {payload}"
        send(process, command)
        expect(process, "OK")

    def step(label):
        lines = expect(client, "STEP " + label)
        for line in lines:
            if line.startswith("JOIN "):
                origin = line.split("source=")[1].split()[0]
                address, port = origin.split(":")
                sources[address] = port
        if label == "two":
            assert any("truncated=true admitted=false" in line for line in lines)

    def resume(label):
        send(client, label)

    def joined(dev, present):
        memberships = ip("maddr", "show", "dev", dev)
        assert (GROUP in memberships.split()) == present, memberships
        print("MEMBERSHIP", dev, GROUP, present)

    print(docker("exec", hub, "uname", "-srmo"))
    a = link("patha", "192.0.2.1", "200")
    b = link("pathb", "192.0.2.2", "10")
    index = ip("-o", "link", "show", "dev", "patha").split(":")[0]
    print(ip("route", "show"))
    assert "pathb" in ip("route", "get", REMOTE)
    client = launch(hub, "env", "WW_TOPIC_VETH=isolated", "TOPIC_WASM=/cell.wasm",
                    "/probe", "--exact", TEST, "--ignored", "--nocapture")
    step("initial")
    joined("patha", True)
    joined("pathb", True)
    peer(a, "expect 192.0.2.1 test")
    peer(a, "expect 192.0.2.1 test")
    peer(b, "expect 192.0.2.2 test")
    peer(a, "empty")
    peer(b, "empty")
    peer(a, "noise")
    peer(a, "send 1")
    peer(b, "send 20")
    resume("initial")
    for seq, label in enumerate(["two", "three", "four", "five"], 2):
        step(label)
        peer(a, f"send {seq}")
        resume(label)

    step("replace")
    joined("patha", False)
    joined("pathb", True)
    ip("addr", "del", "192.0.2.1/24", "dev", "patha")
    address("patha", "192.0.2.3", "200")
    resume("replace")
    step("replaced")
    peer(a, "expect 192.0.2.3 test")
    peer(a, "empty")
    peer(a, "send 6")
    resume("replaced")

    step("delete")
    ip("link", "del", "patha")
    ip("addr", "add", "192.0.2.3/32", "dev", "pathb")
    assert "pathb" in ip("route", "get", REMOTE, "from", "192.0.2.3")
    resume("delete")
    step("reuse")
    peer(b, "expect 192.0.2.2 survivor")
    peer(b, "empty")
    ip("addr", "del", "192.0.2.3/32", "dev", "pathb")
    c = link("patha", "192.0.2.3", "200", index)
    resume("reuse")
    step("fresh")
    peer(c, "expect 192.0.2.3 test")
    peer(c, "empty")
    peer(c, "send 7")
    resume("fresh")

    step("epoch")
    peer(c, "send 8")
    peer(b, "send 21")
    resume("epoch")
    step("queued")
    for endpoint, seq in [(c, 9), (b, 22)]:
        peer(endpoint, f"send {seq}")
        # A single outstanding callback on each link holds these frames
        # in the production FIFOs. Wait for the Host admission barriers.
        line = client.stdout.readline().strip()
        print(line)
        assert line.startswith("RX ") and line.endswith("admitted=true"), line
    resume("queued")
    step("closed")
    for dev in ["patha", "pathb"]:
        joined(dev, False)
    assert not docker("exec", hub, "ss", "-Huan")
    print("CLEAN no UDP sockets in the hub namespace")
    for endpoint in [b, c]:
        peer(endpoint, "empty")
    resume("closed")
    expect(client, f"test {TEST} ... ok")
    assert client.wait(timeout=10) == 0


def expired(*_):
    raise TimeoutError("multicast qualification deadline")


if __name__ == "__main__":
    if not __debug__:
        raise RuntimeError("Python assertions must be enabled")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("wasm", type=Path)
    parser.add_argument("image")
    parser.add_argument("--python", default="python:3.13-slim-trixie")
    with ExitStack() as stack:
        signal.signal(signal.SIGALRM, expired)
        signal.alarm(120)
        try:
            qualify(stack, parser.parse_args())
        finally:
            signal.alarm(0)
    print("PASS isolated P3 multicast and socket cleanup")

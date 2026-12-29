"""Drive a multi-Host disconnected-LAN qualification in isolated Linux namespaces.

See tests/fixtures/topic/disconnected-lan.md (and survey-v1.md). Each Host
process runs production networking components and the compiled production
discovery Cell in a private network namespace attached to a private bridge.
The driver owns veth topology, partitions, address changes and tc counters.

This is container/veth fixture evidence, not physical two-machine acceptance
or a stock FHS/PID0 activation claim.
"""

import argparse
import json
import re
import signal
import subprocess as sp
import threading
import time
from contextlib import ExitStack
from pathlib import Path

TEST = "datagram::tests::disconnected_lan::disconnected_lan_host"
GROUP = "228.8.8.8:8822"
ISOLATED_GROUPS = ("228.8.8.8:8822", "228.8.8.9:8822")
TCP_PORT = "43144"
QUIC_PORT = "43145"
CID_BEFORE = "bafkr4ifcoue3f52zpzpz2xei7dqhs3gajm326llyljbwisxkwea7hbowyy"
CID_AFTER = "bafkreigh2akiscaildcqabsyg3dfr6chu3fgpregiymsck7e7aqa4s52zy"
SCENARIOS = ("tcp", "quic", "dual", "silent", "closed", "identity", "lifecycle")
PRINT_LOCK = threading.Lock()


def say(text):
    with PRINT_LOCK:
        print(text, flush=True)


def docker(*args, timeout=20):
    return sp.check_output(["docker", *args], text=True, timeout=timeout).strip()


def run(node, *args, timeout=20):
    return docker("exec", node, *args, timeout=timeout)


def kvs(line):
    return {
        token.split("=", 1)[0]: token.split("=", 1)[1]
        for token in line.split()[1:]
        if "=" in token
    }


class HostNode:
    def __init__(self, node, name, ip, transport):
        self.id = node
        self.name = name
        self.ip = ip
        self.transport = transport


class Lab:
    def __init__(self, stack, binary, wasm, image, transport):
        self.stack = stack
        self.binary = binary
        self.wasm = wasm
        self.image = image
        self.transport = transport
        self.hub = docker(
            "run", "-d", "--pull=never", "--network=none", "--cap-drop=ALL",
            "--cap-add=NET_ADMIN", "--entrypoint", "sh", image,
            "-c", "echo $$; exec sleep 240",
        )
        stack.callback(self._cleanup_container, self.hub)
        run(self.hub, "ip", "link", "set", "lo", "up")
        run(self.hub, "ip", "link", "add", "lan0", "type", "bridge")
        run(self.hub, "ip", "link", "set", "lan0", "up")
        run(self.hub, "ip", "link", "set", "lan0", "type", "bridge",
            "mcast_snooping", "0")

    def _cleanup_container(self, node):
        sp.run(["docker", "rm", "-f", node], stdout=sp.DEVNULL,
               stderr=sp.DEVNULL, timeout=20)

    def _filter(self, node, direction, pref, protocol, match, action="pass"):
        run(node, "tc", "filter", "add", "dev", "eth0", direction,
            "protocol", "ip", "pref", str(pref), "flower", *protocol, *match,
            "action", action)

    def add_host(self, name, ip, drop_data=False, drop_quic=False):
        node = docker(
            "run", "-d", "--pull=never", "--network=none",
            "--pid=container:" + self.hub, "--cap-drop=ALL",
            "--cap-add=NET_ADMIN", "-v",
            f"{self.binary.resolve(strict=True)}:/probe:ro", "-v",
            f"{self.wasm.resolve(strict=True)}:/discovery.wasm:ro",
            "--entrypoint", "sh", self.image,
            "-c", "echo $$; exec sleep 240",
        )
        self.stack.callback(self._cleanup_container, node)
        pid = docker("logs", node)
        assert pid.isdecimal() and int(pid) > 1, pid
        port = "lan" + name
        run(self.hub, "ip", "link", "add", port, "type", "veth",
            "peer", "name", "eth0", "netns", pid)
        run(self.hub, "ip", "link", "set", port, "master", "lan0", "up")
        run(node, "ip", "link", "set", "lo", "up")
        run(node, "ip", "link", "set", "eth0", "up")
        run(node, "ip", "addr", "add", f"{ip}/24", "dev", "eth0")
        run(node, "tc", "qdisc", "add", "dev", "eth0", "clsact")
        # ingress: discovery multicast, TCP SYNs, QUIC, all TCP to service
        self._filter(node, "ingress", 1, ["ip_proto", "udp"],
                     ["dst_port", "8822"])
        self._filter(node, "ingress", 2, ["ip_proto", "tcp"],
                     ["tcp_flags", "0x02/0x12", "dst_port", TCP_PORT],
                     "drop" if drop_data else "pass")
        self._filter(node, "ingress", 3, ["ip_proto", "udp"],
                     ["dst_port", QUIC_PORT],
                     "drop" if (drop_data or drop_quic) else "pass")
        self._filter(node, "ingress", 4, ["ip_proto", "tcp"],
                     ["dst_port", TCP_PORT],
                     "drop" if drop_data else "pass")
        # egress: discovery multicast
        self._filter(node, "egress", 1, ["ip_proto", "udp"],
                     ["dst_port", "8822"])
        return HostNode(node, name, ip, self.transport)

    def set_data_filters(self, node, action):
        specs = [
            (2, ["ip_proto", "tcp"],
             ["tcp_flags", "0x02/0x12", "dst_port", TCP_PORT]),
            (3, ["ip_proto", "udp"], ["dst_port", QUIC_PORT]),
            (4, ["ip_proto", "tcp"], ["dst_port", TCP_PORT]),
        ]
        for pref, protocol, match in specs:
            run(node.id, "tc", "filter", "del", "dev", "eth0", "ingress",
                "pref", str(pref))
            self._filter(node.id, "ingress", pref, protocol, match, action)


def tc_counts(node):
    result = {}
    mapping = {
        "ingress": {
            1: ("multicast_rx_bytes", "multicast_rx_pkts"),
            2: ("tcp_syn_bytes", "tcp_syn_pkts"),
            3: ("quic_bytes", "quic_pkts"),
            4: ("tcp_bytes", "tcp_pkts"),
        },
        "egress": {
            1: ("multicast_tx_bytes", "multicast_tx_pkts"),
        },
    }
    for direction, prefs in mapping.items():
        text = run(node.id, "tc", "-s", "filter", "show", "dev", "eth0",
                   direction)
        current = None
        for line in text.splitlines():
            match = re.search(r"filter .*pref (\d+)", line)
            if match:
                current = int(match.group(1))
            match = re.search(r"Sent (\d+) bytes (\d+) pkt", line)
            if match and current in prefs:
                byte_key, packet_key = prefs[current]
                result[byte_key] = int(match.group(1))
                result[packet_key] = int(match.group(2))
    return result


class HostProcess:
    def __init__(self, node, seed_byte, transport, group=GROUP, fake_quic=False):
        self.node = node
        self.name = node.name
        self.transport = transport
        self.group = group
        self.fake_quic = fake_quic
        self.seed = bytes([seed_byte]) * 32
        self.lines = []
        self.lock = threading.Condition()
        self.popen = None
        self.reader = None
        self.identity = {}
        self.listeners = []
        self.last_command_ms = 0.0

    def start(self, timeout=45):
        env = {
            "WW_LAN_NAME": self.name,
            "WW_LAN_SEED": self.seed.hex(),
            "WW_LAN_TRANSPORTS": self.transport,
            "WW_LAN_TCP_PORT": TCP_PORT,
            "WW_LAN_QUIC_PORT": QUIC_PORT,
            "WW_LAN_GROUP": self.group,
            "DISCOVERY_WASM": "/discovery.wasm",
            "NO_COLOR": "1",
        }
        if self.fake_quic:
            env["WW_LAN_FAKE_QUIC"] = "1"
        command = ["docker", "exec", "-i", "--user=65534:65534"]
        for key, value in env.items():
            command.extend(["-e", f"{key}={value}"])
        command.extend([
            self.node.id, "/probe", "--exact", TEST, "--ignored", "--nocapture",
        ])
        self.popen = sp.Popen(
            command, stdin=sp.PIPE, stdout=sp.PIPE, stderr=sp.STDOUT,
            text=True, bufsize=1,
        )
        self.reader = threading.Thread(target=self._read, daemon=True)
        self.reader.start()
        self.wait_prefix("READY ", timeout=timeout)
        identity = self.line_with_prefix("IDENTITY ")
        assert identity is not None, self.name
        self.identity = kvs(identity)
        self.listeners = [
            kvs(line)["address"] for _, line in self._snapshot()
            if line.startswith("LISTEN ")
        ]
        return self

    def _read(self):
        for line in self.popen.stdout:
            line = line.rstrip("\n")
            with self.lock:
                self.lines.append((time.monotonic(), line))
                self.lock.notify_all()
            say(f"[{self.name}] {line}")

    def _snapshot(self):
        with self.lock:
            return list(self.lines)

    def line_with_prefix(self, prefix):
        for _, line in self._snapshot():
            if line.startswith(prefix):
                return line
        return None

    def count(self):
        with self.lock:
            return len(self.lines)

    def send(self, line):
        say(f"[{self.name}->] {line}")
        self.popen.stdin.write(line + "\n")
        self.popen.stdin.flush()

    def wait_prefix(self, prefix, after=0, timeout=30):
        deadline = time.monotonic() + timeout
        with self.lock:
            while True:
                for index in range(after, len(self.lines)):
                    line = self.lines[index][1]
                    if line.startswith(prefix):
                        return index, line
                if self.popen.poll() is not None:
                    tail = "\n".join(line for _, line in self.lines[-20:])
                    raise RuntimeError(
                        f"{self.name} exited {self.popen.returncode} before {prefix!r}\n{tail}"
                    )
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    tail = "\n".join(line for _, line in self.lines[-20:])
                    raise TimeoutError(
                        f"{self.name} timed out waiting for {prefix!r}\n{tail}"
                    )
                self.lock.wait(remaining)

    def wait_contains(self, prefix, substring, after=0, timeout=30):
        deadline = time.monotonic() + timeout
        with self.lock:
            while True:
                for index in range(after, len(self.lines)):
                    line = self.lines[index][1]
                    if line.startswith(prefix) and substring in line:
                        return index, line
                if self.popen.poll() is not None:
                    tail = "\n".join(line for _, line in self.lines[-20:])
                    raise RuntimeError(
                        f"{self.name} exited {self.popen.returncode} before "
                        f"{prefix!r} containing {substring!r}\n{tail}"
                    )
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    tail = "\n".join(line for _, line in self.lines[-20:])
                    raise TimeoutError(
                        f"{self.name} timed out waiting for {prefix!r} "
                        f"containing {substring!r}\n{tail}"
                    )
                self.lock.wait(remaining)

    def wait_count_prefix(self, prefix, count, after=0, timeout=30):
        deadline = time.monotonic() + timeout
        with self.lock:
            while True:
                found = []
                for index in range(after, len(self.lines)):
                    line = self.lines[index][1]
                    if line.startswith(prefix):
                        found.append((index, line))
                if len(found) >= count:
                    return found[:count]
                if self.popen.poll() is not None:
                    tail = "\n".join(line for _, line in self.lines[-20:])
                    raise RuntimeError(
                        f"{self.name} exited {self.popen.returncode} before "
                        f"{count} {prefix!r}\n{tail}"
                    )
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    tail = "\n".join(line for _, line in self.lines[-20:])
                    raise TimeoutError(
                        f"{self.name} timed out waiting for {count} {prefix!r}\n{tail}"
                    )
                self.lock.wait(remaining)

    def command(self, line, response_prefix, timeout=30):
        mark = self.count()
        started = time.monotonic()
        self.send(line)
        _, response = self.wait_prefix(response_prefix, after=mark,
                                       timeout=timeout)
        self.last_command_ms = round((time.monotonic() - started) * 1000, 1)
        return response

    def send_submit(self, peer, candidates):
        self.send(f"SUBMIT {peer} {','.join(candidates)}")

    def direct_submit(self, peer, candidates, timeout=10):
        mark = self.count()
        started = time.monotonic()
        self.send_submit(peer, candidates)
        _, line = self.wait_prefix("DIRECT ", after=mark, timeout=timeout)
        self.last_command_ms = round((time.monotonic() - started) * 1000, 1)
        return line

    def connected(self, value, after=0, timeout=25):
        index, line = self.wait_contains(
            "EVENT CONNECTED ", f"value={str(value).lower()}", after=after,
            timeout=timeout,
        )
        return index, line

    def line_time(self, index):
        with self.lock:
            return self.lines[index][0]

    def lines_after(self, after=0):
        return [line for _, line in self._snapshot()[after:]]

    def event_lines(self, prefix, after=0):
        return [
            line for _, line in self._snapshot()[after:]
            if line.startswith(prefix)
        ]

    def submits(self, after=0):
        result = []
        for line in self.lines_after(after):
            if line.startswith("SUBMIT "):
                entry = kvs(line)
                candidates = []
                for item in entry.get("candidates", "").split(","):
                    if not item:
                        continue
                    transport, destination = item.split("@", 1)
                    candidates.append({
                        "transport": transport,
                        "destination": destination,
                    })
                entry["candidates"] = candidates
                result.append(entry)
        return result


def wait_no_multicast_socket(node, timeout=5):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        sockets = run(node.id, "ss", "-Huan")
        if ":8822" not in sockets:
            return
        time.sleep(0.05)
    raise TimeoutError(
        f"{node.name} retained a discovery multicast socket: "
        + run(node.id, "ss", "-Huan")
    )


def kill_established(node, peer_ip):
    # Controlled teardown for the partition scenario: the link is already
    # down, so the Host cannot immediately redial. ss -K removes the
    # established kernel socket view without waiting for TCP retransmission
    # timeout. The kernel may report EINVAL for non-applicable sockets; the
    # driver verifies the resulting state with wait_established_empty.
    sp.run(
        ["docker", "exec", node.id, "ss", "-K", "dst", peer_ip],
        stdout=sp.DEVNULL, stderr=sp.DEVNULL, timeout=10,
    )


def established_lines(node):
    output = run(node.id, "ss", "-Htn", "state", "established")
    return [line.strip() for line in output.splitlines() if line.strip()]


def wait_established_empty(node, timeout=5):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if not established_lines(node):
            return
        time.sleep(0.02)
    raise TimeoutError(
        f"{node.name} retained an established socket during partition: "
        + "; ".join(established_lines(node))
    )


def wait_established_local(node, ip, timeout=10):
    deadline = time.monotonic() + timeout
    prefix = f"{ip}:"
    while time.monotonic() < deadline:
        matches = [line for line in established_lines(node) if prefix in line]
        if matches:
            return matches
        time.sleep(0.02)
    raise TimeoutError(
        f"{node.name} did not establish a connection on {ip}: "
        + "; ".join(established_lines(node))
    )


def ss_lines(node, *args):
    output = run(node.id, "ss", *args)
    return [line.strip() for line in output.splitlines() if line.strip()]


def socket_summary(node):
    syn_sent = ss_lines(node, "-Htan", "state", "syn-sent")
    established = ss_lines(node, "-Htan", "state", "established")
    udp = ss_lines(node, "-Huan")
    udp_established = [
        line for line in udp
        if line.split() and line.split()[0] == "ESTAB"
    ]
    return {
        "tcp_syn_sent": syn_sent,
        "tcp_established": established,
        "udp": udp,
        "udp_established": udp_established,
    }


def established_transports(summaries, traffic):
    # Report TCP when an established TCP socket is observed; otherwise infer
    # QUIC from non-TCP traffic plus authenticated connectivity. Linux `ss`
    # shows QUIC sockets as unconnected UDP, and libp2p may hold connections on
    # multiple transports, so the raw socket lines are recorded separately.
    if any(any(f":{TCP_PORT}" in line for line in summary["tcp_established"])
           for summary in summaries.values()):
        return ["tcp"]
    if "quic" in traffic:
        return ["quic"]
    return []


def run_scenario(args, scenario):
    record = {"scenario": scenario}
    say(f"\n=== scenario {scenario} ===")
    transports = {
        "tcp": ("tcp", "tcp"),
        "quic": ("quic", "quic"),
        "dual": ("dual", "dual"),
        "silent": ("dual", "dual"),
        "closed": ("dual", "tcp"),
        "identity": ("dual", "dual"),
        "lifecycle": ("dual", "dual"),
    }[scenario]
    auto = scenario in ("tcp", "quic", "dual", "silent", "closed")
    with ExitStack() as stack:
        lab = Lab(stack, args.binary, args.wasm, args.image, scenario)
        node_a = lab.add_host("a", "10.42.0.1",
                              drop_quic=(scenario == "silent"))
        node_b = lab.add_host("b", "10.42.0.2",
                              drop_quic=(scenario == "silent"),
                              drop_data=(scenario == "lifecycle"))
        for node in (node_a, node_b):
            kubo = run(
                node.id, "sh", "-c",
                'if command -v ipfs >/dev/null 2>&1 || '
                '[ -n "${IPFS_API:-}" ]; then echo present; '
                "else echo absent; fi",
            )
            assert kubo == "absent", (node.name, kubo)
        record["kubo_dependency"] = (
            "absent: no ipfs executable or IPFS_API in either Host namespace; "
            "Net::new(kubo_bootstrap=None, kubo_peers=[])"
        )
        group_a, group_b = (GROUP, GROUP) if auto else ISOLATED_GROUPS
        host_b = HostProcess(
            node_b, 0xB2, transports[1], group=group_b,
            fake_quic=(scenario == "closed"),
        ).start()
        processes = [host_b]
        stack.callback(lambda: [p.popen.kill() for p in processes
                               if p.popen and p.popen.poll() is None])

        if auto:
            # Provider registered before any peer exists or any contact occurs.
            provided = host_b.command(f"PROVIDE {CID_BEFORE}", "PROVIDED ")
            record["provider_before_contact"] = {
                "ok": True,
                "driver_ms": host_b.last_command_ms,
                "host_elapsed_ms": int(kvs(provided)["elapsed_ms"]),
            }

        started_a = time.monotonic()
        host_a = HostProcess(node_a, 0xA1, transports[0], group=group_a).start()
        spawn_to_ready_ms = round((time.monotonic() - started_a) * 1000, 1)
        processes.append(host_a)
        record["spawn_to_ready_ms"] = spawn_to_ready_ms
        record["ready_a_ms"] = int(kvs(
            host_a.line_with_prefix("READY ")
        )["elapsed_ms"])
        record["cell_started_a_ms"] = int(kvs(
            host_a.line_with_prefix("EVENT CELL_STARTED ")
        )["elapsed_ms"])
        generation_a = host_a.line_with_prefix("EVENT GENERATION ")
        if generation_a is None:
            _, generation_a = host_a.wait_prefix("EVENT GENERATION ",
                                                 after=0, timeout=10)
        record["generation_a_ms"] = int(kvs(generation_a)["elapsed_ms"])
        peer_a = host_a.identity["peer_id"]
        peer_b = host_b.identity["peer_id"]
        hex_a = host_a.identity["peer_hex"]
        hex_b = host_b.identity["peer_hex"]
        record["advertised"] = {
            "a": [kvs(line)["address"] for line in host_a.event_lines("ADVERTISE ")],
            "b": [kvs(line)["address"] for line in host_b.event_lines("ADVERTISE ")],
        }

        if auto:
            _, connected_a = host_a.connected(True, after=0)
            _, connected_b = host_b.connected(True, after=0)
            record["cold_contact_driver_ms"] = round(
                (time.monotonic() - started_a) * 1000, 1
            )
            record["ready_to_contact_driver_ms"] = round(
                record["cold_contact_driver_ms"] - spawn_to_ready_ms, 1
            )
            record["cold_contact_host_ms"] = int(kvs(connected_a)["elapsed_ms"])
            record["connected_a_ms"] = int(kvs(connected_a)["elapsed_ms"])
            record["connected_b_ms"] = int(kvs(connected_b)["elapsed_ms"])
            record["ready_to_contact_ms"] = (
                record["connected_a_ms"] - record["ready_a_ms"]
            )
            record["cell_to_contact_ms"] = (
                record["connected_a_ms"] - record["cell_started_a_ms"]
            )
            record["generation_to_contact_ms"] = (
                record["connected_a_ms"] - record["generation_a_ms"]
            )

            # Traffic and socket evidence before additional RPC connections.
            connection_counts = {
                "a": tc_counts(node_a),
                "b": tc_counts(node_b),
            }
            contact_sockets = {
                "a": socket_summary(node_a),
                "b": socket_summary(node_b),
            }
            submits_a = host_a.submits(after=0)
            submits_b = host_b.submits(after=0)
            record["submits_a"] = submits_a
            record["submits_b"] = submits_b
            record["tc_after_contact"] = connection_counts
            record["sockets_after_contact"] = contact_sockets
            transports_seen = sorted({
                candidate["transport"]
                for item in submits_a + submits_b
                for candidate in item["candidates"]
            })
            record["transports_seen"] = transports_seen
            carried = []
            if any(connection_counts[node][key] > 0
                   for node in ("a", "b")
                   for key in ("tcp_syn_pkts", "tcp_pkts")):
                carried.append("tcp")
            if any(connection_counts[node]["quic_pkts"] > 0
                   for node in ("a", "b")):
                carried.append("quic")
            established = established_transports(contact_sockets, carried)
            record["traffic_transports"] = carried
            record["contact_transports"] = established
            if scenario == "tcp":
                assert transports_seen and set(transports_seen) == {"tcp"}, submits_a + submits_b
                assert connection_counts["a"]["quic_pkts"] == 0
                assert connection_counts["b"]["quic_pkts"] == 0
                assert (connection_counts["a"]["tcp_syn_pkts"] > 0
                        or connection_counts["b"]["tcp_syn_pkts"] > 0)
                assert carried == ["tcp"], carried
                assert "tcp" in established, contact_sockets
            elif scenario == "quic":
                assert transports_seen and set(transports_seen) == {"quic"}, submits_a + submits_b
                assert connection_counts["a"]["tcp_syn_pkts"] == 0
                assert connection_counts["b"]["tcp_syn_pkts"] == 0
                assert (connection_counts["a"]["quic_pkts"] > 0
                        or connection_counts["b"]["quic_pkts"] > 0)
                assert carried == ["quic"], carried
                if established:
                    assert "quic" in established, contact_sockets
            elif scenario == "dual":
                assert set(transports_seen) == {"tcp", "quic"}, (
                    submits_a + submits_b
                )
                assert carried, connection_counts
            elif scenario == "silent":
                assert set(transports_seen) == {"tcp", "quic"}, (
                    submits_a + submits_b
                )
                assert (connection_counts["a"]["quic_pkts"] > 0
                        or connection_counts["b"]["quic_pkts"] > 0), connection_counts
                assert (connection_counts["a"]["tcp_syn_pkts"] > 0
                        or connection_counts["b"]["tcp_syn_pkts"] > 0), connection_counts
                assert "tcp" in established, contact_sockets
                assert "quic" not in established, contact_sockets
                assert record["ready_to_contact_driver_ms"] < 2000, record
            elif scenario == "closed":
                assert set(transports_seen) == {"tcp", "quic"}, (
                    submits_a + submits_b
                )
                assert host_b.event_lines("ADVERTISE "), record["advertised"]
                assert connection_counts["b"]["quic_pkts"] > 0, connection_counts
                assert (connection_counts["a"]["tcp_syn_pkts"] > 0
                        or connection_counts["b"]["tcp_syn_pkts"] > 0), connection_counts
                assert "tcp" in established, contact_sockets
                assert record["ready_to_contact_driver_ms"] < 2000, record

            # Discovery confers no authority: neither Host executes the
            # challenge service before an explicit authenticated invocation.
            before_a = host_a.command("CHALLENGE_COUNT", "CHALLENGE_COUNT ")
            before_b = host_b.command("CHALLENGE_COUNT", "CHALLENGE_COUNT ")
            assert int(kvs(before_a)["count"]) == 0, before_a
            assert int(kvs(before_b)["count"]) == 0, before_b
            record["challenge_calls_before_invocation"] = {"a": 0, "b": 0}

            # Application Vat listener: each Host authorizes only the other Host's
            # identity key (by PeerID public key).
            service_a = host_a.command(
                "SERVICE " + host_b.identity["public_key"], "SERVICE_READY "
            )
            service_b = host_b.command(
                "SERVICE " + host_a.identity["public_key"], "SERVICE_READY "
            )
            record["service_ready"] = {
                "a_driver_ms": host_a.last_command_ms,
                "b_driver_ms": host_b.last_command_ms,
                "a_host_elapsed_ms": int(kvs(service_a)["elapsed_ms"]),
                "b_host_elapsed_ms": int(kvs(service_b)["elapsed_ms"]),
            }

            call_ab = host_a.command(f"CALL {peer_b} challenge", "CALL ")
            call_ab_ms = host_a.last_command_ms
            assert call_ab.startswith("CALL authorized granted "), call_ab
            assert kvs(call_ab)["peer"] == hex_b, (call_ab, hex_b)
            call_ba = host_b.command(f"CALL {peer_a} challenge", "CALL ")
            call_ba_ms = host_b.last_command_ms
            assert call_ba.startswith("CALL authorized granted "), call_ba
            assert kvs(call_ba)["peer"] == hex_a, (call_ba, hex_a)
            count_b = host_b.command("CHALLENGE_COUNT", "CHALLENGE_COUNT ")
            assert int(kvs(count_b)["count"]) == 1, count_b
            count_a = host_a.command("CHALLENGE_COUNT", "CHALLENGE_COUNT ")
            assert int(kvs(count_a)["count"]) == 1, count_a
            denied = host_a.command(
                f"UNAUTHORIZED_CALL {peer_b} challenge", "CALL "
            )
            denied_ms = host_a.last_command_ms
            assert denied.startswith("CALL unauthorized "), denied
            assert "status=Denied" in denied, denied
            count_b_after = host_b.command("CHALLENGE_COUNT", "CHALLENGE_COUNT ")
            assert int(kvs(count_b_after)["count"]) == 1, count_b_after
            record["authorized_calls"] = {
                "a_to_b_driver_ms": call_ab_ms,
                "b_to_a_driver_ms": call_ba_ms,
                "unauthorized_driver_ms": denied_ms,
                "unauthorized": denied,
            }

            # Provider discovery by key: one registered before first contact, one
            # registered after contact, each in both directions.
            found_before = host_a.command(f"FIND {CID_BEFORE} 4", "FOUND ")
            found_before_ms = host_a.last_command_ms
            assert peer_b in kvs(found_before)["records"], found_before
            record["provider_before_found_driver_ms"] = found_before_ms
            provided_after = host_a.command(
                f"PROVIDE {CID_AFTER}", "PROVIDED "
            )
            provided_after_ms = host_a.last_command_ms
            found_after = host_b.command(f"FIND {CID_AFTER} 4", "FOUND ")
            found_after_ms = host_b.last_command_ms
            assert peer_a in kvs(found_after)["records"], found_after
            record["provider_after_contact"] = {
                "provide_driver_ms": provided_after_ms,
                "find_driver_ms": found_after_ms,
            }

            if scenario == "dual":
                # Established authenticated connections survive interface
                # generation retirement; only the watcher/grant generation ends.
                retired = host_a.command("RETIRE", "RETIRED ", timeout=10)
                wait_no_multicast_socket(node_a, timeout=5)
                call_ab2 = host_a.command(f"CALL {peer_b} challenge", "CALL ")
                call_ab2_ms = host_a.last_command_ms
                assert call_ab2.startswith("CALL authorized granted "), call_ab2
                call_ba2 = host_b.command(f"CALL {peer_a} challenge", "CALL ")
                call_ba2_ms = host_b.last_command_ms
                assert call_ba2.startswith("CALL authorized granted "), call_ba2
                count_a2 = host_a.command("CHALLENGE_COUNT", "CHALLENGE_COUNT ")
                assert int(kvs(count_a2)["count"]) == 2, count_a2
                count_b2 = host_b.command("CHALLENGE_COUNT", "CHALLENGE_COUNT ")
                assert int(kvs(count_b2)["count"]) == 2, count_b2
                record["retirement_established"] = {
                    "driver_ms": host_a.last_command_ms,
                    "line": retired,
                    "calls_after_driver_ms": {
                        "a_to_b": call_ab2_ms,
                        "b_to_a": call_ba2_ms,
                    },
                    "challenge_counts": {"a": 2, "b": 2},
                }

            if scenario == "tcp":
                # Partition, address replacement on the same interface, and
                # restoration. Bringing the link down retires the interface
                # generation and closes the established connection; the driver
                # waits for that state before replacing the address.
                record["partition"] = {}
                mark_a = host_a.count()
                mark_b = host_b.count()
                run(node_b.id, "ip", "link", "set", "eth0", "down")
                wait_no_multicast_socket(node_b)
                kill_established(node_a, node_b.ip)
                kill_established(node_b, node_a.ip)
                wait_established_empty(node_a)
                wait_established_empty(node_b)
                _, disconnected_a = host_a.connected(False, after=mark_a)
                _, disconnected_b = host_b.connected(False, after=mark_b)
                run(node_b.id, "ip", "addr", "del", f"{node_b.ip}/24", "dev", "eth0")
                new_ip = "10.42.0.3"
                run(node_b.id, "ip", "addr", "add", f"{new_ip}/24", "dev", "eth0")
                record["partition"]["disconnected_ms"] = {
                    "a": int(kvs(disconnected_a)["elapsed_ms"]),
                    "b": int(kvs(disconnected_b)["elapsed_ms"]),
                }
                restore_mark_a = host_a.count()
                restore_mark_b = host_b.count()
                restore_started = time.monotonic()
                run(node_b.id, "ip", "link", "set", "eth0", "up")

                healed_a_index, healed_a = host_a.connected(
                    True, after=restore_mark_a
                )
                healed_b_index, healed_b = host_b.connected(
                    True, after=restore_mark_b
                )
                record["partition"]["healed_driver_ms"] = round(
                    (host_a.line_time(healed_a_index) - restore_started) * 1000,
                    1,
                )
                record["partition"]["healed_ms"] = {
                    "a": int(kvs(healed_a)["elapsed_ms"]),
                    "b": int(kvs(healed_b)["elapsed_ms"]),
                }
                record["partition"]["new_address"] = new_ip
                new_connections = wait_established_local(node_b, new_ip)
                record["partition"]["established_on_new_address"] = new_connections
                restored_submits = host_a.submits(after=restore_mark_a)
                record["partition"]["submits_a"] = restored_submits

                # Provider registration survives the partition and address change;
                # authenticated calls work in both directions after restoration.
                found_restored = host_a.command(f"FIND {CID_BEFORE} 4", "FOUND ")
                record["partition"]["provider_found_driver_ms"] = (
                    host_a.last_command_ms
                )
                assert peer_b in kvs(found_restored)["records"], found_restored
                record["partition"]["provider_found_records"] = kvs(
                    found_restored
                )["records"]
                assert f"/ip4/{new_ip}/" in record["partition"][
                    "provider_found_records"
                ], record["partition"]["provider_found_records"]
                call_ab2 = host_a.command(f"CALL {peer_b} challenge", "CALL ")
                call_ab2_ms = host_a.last_command_ms
                assert call_ab2.startswith("CALL authorized granted "), call_ab2
                call_ba2 = host_b.command(f"CALL {peer_a} challenge", "CALL ")
                call_ba2_ms = host_b.last_command_ms
                assert call_ba2.startswith("CALL authorized granted "), call_ba2
                count_a2 = host_a.command("CHALLENGE_COUNT", "CHALLENGE_COUNT ")
                assert int(kvs(count_a2)["count"]) == 2, count_a2
                count_b2 = host_b.command("CHALLENGE_COUNT", "CHALLENGE_COUNT ")
                assert int(kvs(count_b2)["count"]) == 2, count_b2
                record["partition"]["calls_after_driver_ms"] = {
                    "a_to_b": call_ab2_ms,
                    "b_to_a": call_ba2_ms,
                }

        elif scenario == "identity":
            identity = {}
            record["identity"] = identity
            time.sleep(0.2)
            identity["initial_events"] = {
                "a": host_a.event_lines("EVENT CONNECTED "),
                "b": host_b.event_lines("EVENT CONNECTED "),
            }
            assert not [line for line in identity["initial_events"]["a"]
                        if "value=true" in line], identity["initial_events"]
            assert not [line for line in identity["initial_events"]["b"]
                        if "value=true" in line], identity["initial_events"]
            service_a = host_a.command(
                "SERVICE " + host_b.identity["public_key"], "SERVICE_READY "
            )
            service_b = host_b.command(
                "SERVICE " + host_a.identity["public_key"], "SERVICE_READY "
            )
            identity["service_ready"] = {
                "a_driver_ms": host_a.last_command_ms,
                "b_driver_ms": host_b.last_command_ms,
                "a_host_elapsed_ms": int(kvs(service_a)["elapsed_ms"]),
                "b_host_elapsed_ms": int(kvs(service_b)["elapsed_ms"]),
            }
            candidates = [
                f"tcp@10.42.0.2:{TCP_PORT}",
                f"quic@10.42.0.2:{QUIC_PORT}",
            ]
            identity["candidates"] = candidates
            random_line = host_a.command("RANDOM_PEER", "RANDOM_PEER ")
            wrong_peer = kvs(random_line)["id"]
            identity["wrong_peer_id"] = wrong_peer
            mark_a = host_a.count()
            mark_b = host_b.count()
            before_b = tc_counts(node_b)
            wrong_direct = host_a.direct_submit(wrong_peer, candidates)
            identity["wrong_peer"] = {
                "peer_id": wrong_peer,
                "direct": wrong_direct,
                "driver_ms": host_a.last_command_ms,
            }
            time.sleep(0.6)
            wait_established_empty(node_a, timeout=5)
            wait_established_empty(node_b, timeout=5)
            after_b = tc_counts(node_b)
            wrong_sockets = {
                "a": socket_summary(node_a),
                "b": socket_summary(node_b),
            }
            identity["wrong_peer"].update({
                "events_a": host_a.event_lines("EVENT CONNECTED ", after=mark_a),
                "events_b": host_b.event_lines("EVENT CONNECTED ", after=mark_b),
                "sockets_a": wrong_sockets["a"],
                "sockets_b": wrong_sockets["b"],
                "traffic_b_delta": {
                    key: after_b.get(key, 0) - before_b.get(key, 0)
                    for key in after_b
                },
            })
            assert not [line for line in identity["wrong_peer"]["events_a"]
                        if "value=true" in line], identity["wrong_peer"]
            assert not any(f":{TCP_PORT}" in line
                           for line in wrong_sockets["a"]["tcp_established"]), wrong_sockets
            assert not any(f":{TCP_PORT}" in line
                           for line in wrong_sockets["b"]["tcp_established"]), wrong_sockets
            delta = identity["wrong_peer"]["traffic_b_delta"]
            assert (delta.get("quic_pkts", 0) > 0
                    or delta.get("tcp_syn_pkts", 0) > 0), delta

            correct_mark_a = host_a.count()
            correct_mark_b = host_b.count()
            correct_before_b = tc_counts(node_b)
            correct_started = time.monotonic()
            correct_direct = host_a.direct_submit(peer_b, candidates)
            _, connected_a = host_a.connected(
                True, after=correct_mark_a, timeout=10
            )
            _, connected_b = host_b.connected(
                True, after=correct_mark_b, timeout=10
            )
            correct_after_b = tc_counts(node_b)
            identity["correct_peer"] = {
                "direct": correct_direct,
                "driver_ms": host_a.last_command_ms,
                "contact_driver_ms": round(
                    (time.monotonic() - correct_started) * 1000, 1
                ),
                "connected_ms": {
                    "a": int(kvs(connected_a)["elapsed_ms"]),
                    "b": int(kvs(connected_b)["elapsed_ms"]),
                },
                "events_a": host_a.event_lines("EVENT CONNECTED ", after=correct_mark_a),
                "events_b": host_b.event_lines("EVENT CONNECTED ", after=correct_mark_b),
                "sockets_a": socket_summary(node_a),
                "sockets_b": socket_summary(node_b),
                "traffic_b_delta": {
                    key: correct_after_b.get(key, 0) - correct_before_b.get(key, 0)
                    for key in correct_after_b
                },
            }
            assert kvs(correct_direct)["outcome"] == "ok", correct_direct
            call_ab = host_a.command(f"CALL {peer_b} challenge", "CALL ")
            assert call_ab.startswith("CALL authorized granted "), call_ab
            assert kvs(call_ab)["peer"] == hex_b, (call_ab, hex_b)
            call_ba = host_b.command(f"CALL {peer_a} challenge", "CALL ")
            assert call_ba.startswith("CALL authorized granted "), call_ba
            assert kvs(call_ba)["peer"] == hex_a, (call_ba, hex_a)
            count_b = host_b.command("CHALLENGE_COUNT", "CHALLENGE_COUNT ")
            assert int(kvs(count_b)["count"]) == 1, count_b
            count_a = host_a.command("CHALLENGE_COUNT", "CHALLENGE_COUNT ")
            assert int(kvs(count_a)["count"]) == 1, count_a
            identity["calls"] = {
                "a_to_b_driver_ms": host_a.last_command_ms,
                "a_to_b": call_ab,
                "b_to_a": call_ba,
                "challenge_counts": {"a": 1, "b": 1},
            }

        elif scenario == "lifecycle":
            lifecycle = {}
            record["lifecycle"] = lifecycle
            time.sleep(0.2)
            lifecycle["baseline"] = {
                "sockets_a": socket_summary(node_a),
                "sockets_b": socket_summary(node_b),
                "stats_a": kvs(host_a.command("STATS", "STATS ")),
                "stats_b": kvs(host_b.command("STATS", "STATS ")),
            }
            candidates = [
                f"tcp@10.42.0.2:{TCP_PORT}",
                f"quic@10.42.0.2:{QUIC_PORT}",
            ]
            lifecycle["candidates"] = candidates
            fake_peers = []
            for _ in range(3):
                line = host_a.command("RANDOM_PEER", "RANDOM_PEER ")
                fake_peers.append(kvs(line)["id"])
            pending_peers = [peer_b] + fake_peers
            pending_started = time.monotonic()
            first_direct = host_a.direct_submit(peer_b, candidates)
            lifecycle["first"] = {
                "direct": first_direct,
                "driver_ms": host_a.last_command_ms,
            }
            assert kvs(first_direct)["outcome"] == "ok", first_direct
            time.sleep(0.15)
            one_pending = socket_summary(node_a)
            lifecycle["first_pending"] = {
                "age_ms": round((time.monotonic() - pending_started) * 1000, 1),
                "sockets_a": one_pending,
                "tc_b": tc_counts(node_b),
            }
            assert len(one_pending["tcp_syn_sent"]) >= 1, one_pending

            # Repeating a nomination while its dial is pending is suppressed
            # without consuming another pending slot or opening a socket.
            repeat_direct = host_a.direct_submit(peer_b, candidates)
            lifecycle["repeat_pending"] = {
                "direct": repeat_direct,
                "driver_ms": host_a.last_command_ms,
            }
            assert kvs(repeat_direct)["outcome"] == "error:Failed", repeat_direct
            time.sleep(0.15)
            after_repeat = socket_summary(node_a)
            lifecycle["repeat_pending"]["sockets_a"] = after_repeat
            assert len(after_repeat["tcp_syn_sent"]) == len(
                one_pending["tcp_syn_sent"]
            ), after_repeat

            # Concurrent fan-out of the remaining three peers fills the
            # four-attempt pending budget.
            fanout_started = time.monotonic()
            fanout_mark = host_a.count()
            for peer in fake_peers:
                host_a.send_submit(peer, candidates)
            direct_lines = host_a.wait_count_prefix(
                "DIRECT ", len(fake_peers), after=fanout_mark, timeout=10
            )
            lifecycle["fanout"] = {
                "peers": fake_peers,
                "driver_ms": round((time.monotonic() - fanout_started) * 1000, 1),
                "direct": [line for _, line in direct_lines],
                "submits_a": host_a.submits(after=fanout_mark),
            }
            assert all(kvs(line)["outcome"] == "ok"
                       for _, line in direct_lines), direct_lines

            full_repeat = host_a.direct_submit(peer_b, candidates)
            lifecycle["repeat_full"] = {
                "direct": full_repeat,
                "driver_ms": host_a.last_command_ms,
            }
            assert kvs(full_repeat)["outcome"] == "error:Overloaded", full_repeat

            overload_line = host_a.command("RANDOM_PEER", "RANDOM_PEER ")
            overload_peer = kvs(overload_line)["id"]
            overload_direct = host_a.direct_submit(overload_peer, candidates)
            lifecycle["overload"] = {
                "peer_id": overload_peer,
                "direct": overload_direct,
                "driver_ms": host_a.last_command_ms,
            }
            assert kvs(overload_direct)["outcome"] == "error:Overloaded", overload_direct

            time.sleep(0.4)
            peak = socket_summary(node_a)
            lifecycle["pending_peak"] = {
                "age_ms": round((time.monotonic() - pending_started) * 1000, 1),
                "sockets_a": peak,
                "stats_a": kvs(host_a.command("STATS", "STATS ")),
                "tc_a": tc_counts(node_a),
                "tc_b": tc_counts(node_b),
            }
            assert len(peak["tcp_syn_sent"]) >= len(pending_peers), peak
            time.sleep(0.4)
            persist = socket_summary(node_a)
            lifecycle["pending_persist"] = {
                "age_ms": round((time.monotonic() - pending_started) * 1000, 1),
                "sockets_a": persist,
            }
            assert len(persist["tcp_syn_sent"]) >= len(pending_peers), persist

            retired = host_a.command("RETIRE", "RETIRED ", timeout=10)
            wait_no_multicast_socket(node_a, timeout=5)
            lifecycle["retire"] = {
                "line": retired,
                "driver_ms": host_a.last_command_ms,
            }
            stale_direct = host_a.direct_submit(peer_b, candidates)
            lifecycle["stale"] = {
                "direct": stale_direct,
                "driver_ms": host_a.last_command_ms,
            }
            assert kvs(stale_direct)["outcome"].startswith("error:"), stale_direct
            after_retire = socket_summary(node_a)
            lifecycle["after_retire"] = {
                "age_ms": round((time.monotonic() - pending_started) * 1000, 1),
                "sockets_a": after_retire,
                "events_a": host_a.event_lines("EVENT CONNECTED "),
            }
            assert len(after_retire["tcp_syn_sent"]) >= len(pending_peers), after_retire

            release_started = time.monotonic()
            lab.set_data_filters(node_b, "pass")
            deadline = time.monotonic() + 8
            cleared = None
            while time.monotonic() < deadline:
                summary = socket_summary(node_a)
                if not summary["tcp_syn_sent"] and not summary["tcp_established"]:
                    cleared = summary
                    break
                time.sleep(0.05)
            assert cleared is not None, (
                "pending TCP handshakes did not terminate after release: "
                + json.dumps(socket_summary(node_a))
            )
            time.sleep(0.3)
            wait_established_empty(node_a, timeout=5)
            wait_established_empty(node_b, timeout=5)
            lifecycle["release"] = {
                "release_to_clear_ms": round(
                    (time.monotonic() - release_started) * 1000, 1
                ),
                "total_lifetime_ms": round(
                    (time.monotonic() - pending_started) * 1000, 1
                ),
                "sockets_a": cleared,
                "sockets_b": socket_summary(node_b),
                "events_a": host_a.event_lines("EVENT CONNECTED "),
                "events_b": host_b.event_lines("EVENT CONNECTED "),
            }
            assert not [line for line in lifecycle["release"]["events_a"]
                        if "value=true" in line], lifecycle["release"]
            assert lifecycle["release"]["events_b"], lifecycle["release"]
            assert "value=false" in lifecycle["release"]["events_b"][-1], (
                lifecycle["release"]
            )
            lifecycle["final_stats"] = {
                "a": kvs(host_a.command("STATS", "STATS ")),
                "b": kvs(host_b.command("STATS", "STATS ")),
            }

        if "transports_seen" not in record:
            submits_a = host_a.submits(after=0)
            submits_b = host_b.submits(after=0)
            record["submits_a"] = submits_a
            record["submits_b"] = submits_b
            record["transports_seen"] = sorted({
                candidate["transport"]
                for item in submits_a + submits_b
                for candidate in item["candidates"]
            })

        stats_a = kvs(host_a.command("STATS", "STATS "))
        stats_b = kvs(host_b.command("STATS", "STATS "))
        record["stats"] = {"a": stats_a, "b": stats_b}
        record["tc_final"] = {
            "a": tc_counts(node_a),
            "b": tc_counts(node_b),
        }
        record["hosts"] = {
            "a": {
                "peer_id": peer_a,
                "peer_hex": hex_a,
                "listeners": host_a.listeners,
            },
            "b": {
                "peer_id": peer_b,
                "peer_hex": hex_b,
                "listeners": host_b.listeners,
            },
        }
        for process in [host_a, host_b]:
            process.send("EXIT")
        exit_codes = {}
        for process in [host_a, host_b]:
            code = process.popen.wait(timeout=20)
            if process.reader is not None:
                process.reader.join(timeout=5)
            errors = [
                line for _, line in process._snapshot()
                if line.startswith("ERROR ")
            ]
            assert code == 0, (process.name, code)
            assert not errors, (process.name, errors)
            exit_codes[process.name] = code
        record["exit_codes"] = exit_codes
        say(f"MEASUREMENT {json.dumps(record, sort_keys=True)}")
        return record

def expired(*_):
    raise TimeoutError("disconnected-LAN qualification timed out")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("wasm", type=Path)
    parser.add_argument("image", help="Local Linux image with iproute2")
    parser.add_argument("--scenario", choices=SCENARIOS + ("all",),
                        default="all")
    args = parser.parse_args()
    if not __debug__:
        raise RuntimeError("Python assertions must be enabled")
    signal.signal(signal.SIGALRM, expired)
    signal.alarm(300)
    scenarios = SCENARIOS if args.scenario == "all" else (args.scenario,)
    try:
        records = [run_scenario(args, scenario) for scenario in scenarios]
    finally:
        signal.alarm(0)
    print("PASS container disconnected-LAN harness")
    for record in records:
        print(
            "PASS scenario",
            record["scenario"],
            "nominated",
            record.get("transports_seen", []),
            "contact",
            record.get("contact_transports", []),
            "spawn_ready_ms",
            record.get("spawn_to_ready_ms"),
            "cold_ms",
            record.get("cold_contact_driver_ms"),
            "ready_contact_ms",
            record.get("ready_to_contact_ms"),
        )


if __name__ == "__main__":
    main()

#!/usr/bin/env python3
"""Qualify stock Wetware Hosts on a private OrbStack internal Docker network.

This is virtual LAN / container evidence only. It does not record physical
two-machine disconnected-LAN acceptance for wetware/ww#1050.

The driver first verifies IPv4 multicast both ways and absence of external
routing on a private internal Docker network. It then runs stock `ww boot`
Hosts with the staged stock FHS preloaded into separate real pinned Kubo
0.33.0 instances, disposable homes/identities, and no bootstrap or peer hints.
Each Host has a loopback owner-session probe that uses production Terminal,
Stat, routing, and authenticated VatListener capabilities. Scenarios cover
cold discovery, provider announcements before and after contact, subsequent
lookups, authorized calls both ways, denial, opt-out and TCP/QUIC recovery.
"""

import argparse
import hashlib
import json
from pathlib import Path
import re
import shlex
import shutil
import subprocess
import tempfile
import threading
import time

ROOT = Path(__file__).resolve().parents[1]
GROUP = "228.8.8.8"
GROUP_PORT = 8822
TCP_PORT = 43144
QUIC_PORT = 43145
PROTOCOL = "challenge"
PROBE_TEST = "stock_probe_host"
DEFAULT_RUNTIME_IMAGE = "ww-linux-builder:local"
DEFAULT_KUBO_IMAGE = "ipfs/kubo:v0.33.0"
SCENARIOS = ("probe", "dual", "tcp", "quic", "opt_out")
LINK_DOWN_TIMEOUT = 8.0
RECOVERY_TIMEOUT = 25.0

MCAST_SCRIPT = r"""
import json, socket as s, struct, sys
ip, peer, group, port = sys.argv[1], sys.argv[2], sys.argv[3], int(sys.argv[4])
addr = s.inet_aton(ip)
idx = s.if_nametoindex("eth0")
rx = s.socket(s.AF_INET, s.SOCK_DGRAM)
rx.setsockopt(s.SOL_SOCKET, s.SO_REUSEADDR, 1)
rx.bind(("", port))
rx.setsockopt(s.IPPROTO_IP, s.IP_ADD_MEMBERSHIP, s.inet_aton(group) + addr)
rx.setsockopt(s.IPPROTO_IP, 8, 1)   # IP_PKTINFO
rx.setsockopt(s.IPPROTO_IP, 12, 1)  # IP_RECVTTL
rx.settimeout(8)
tx = s.socket(s.AF_INET, s.SOCK_DGRAM)
tx.bind((ip, 0))
tx.setsockopt(s.IPPROTO_IP, s.IP_MULTICAST_IF, addr)
tx.setsockopt(s.IPPROTO_IP, s.IP_MULTICAST_TTL, 1)
tx.setsockopt(s.IPPROTO_IP, s.IP_MULTICAST_LOOP, 0)
print("READY", flush=True)
sys.stdin.readline()
for i in range(3):
    tx.sendto(f"{ip}-{i}".encode(), (group, port))
received = []
try:
    while len(received) < 3:
        data, control, flags, src = rx.recvmsg(256, 256)
        fields = {(level, kind): value for level, kind, value in control}
        incoming, _, dst = struct.unpack("=I4s4s", fields[(s.IPPROTO_IP, 8)])
        ttl, = struct.unpack("=i", fields[(s.IPPROTO_IP, s.IP_TTL)])
        received.append({
            "src": src[0],
            "port": src[1],
            "payload": data.decode(),
            "incoming_ifindex": incoming,
            "dst": s.inet_ntoa(dst),
            "ttl": ttl,
        })
except s.timeout:
    pass
print("RESULT " + json.dumps({
    "local": ip, "peer": peer, "ifindex": idx,
    "received": received, "received_count": len(received),
}), flush=True)
"""


EXTERNAL_PROBE = r"""
import json, socket
results = {}
for host, port in [("1.1.1.1", 443), ("8.8.8.8", 53), ("192.0.2.1", 80)]:
    sock = socket.socket()
    sock.settimeout(1.5)
    try:
        sock.connect((host, port))
        results[f"{host}:{port}"] = "connected"
    except OSError as error:
        results[f"{host}:{port}"] = f"failed:{error.errno}:{error.strerror}"
    finally:
        sock.close()
print(json.dumps(results, sort_keys=True))
"""


def run(command, check=True, timeout=60):
    result = subprocess.run(command, text=True, capture_output=True, timeout=timeout)
    if check and result.returncode != 0:
        raise RuntimeError(
            f"command failed ({result.returncode}): {command}\n"
            f"stdout:\n{result.stdout}\nstderr:\n{result.stderr}"
        )
    return result


def docker(*args, check=True, timeout=60):
    return run(["docker", *args], check=check, timeout=timeout)


def sha256_file(path):
    digest = hashlib.sha256()
    with Path(path).open("rb") as source:
        for chunk in iter(lambda: source.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def parse_keygen_output(text):
    peer = re.search(r"Peer ID:\s+(\S+)", text)
    verifying = re.search(r"Verifying key:\s+([0-9a-f]+)", text)
    if not peer or not verifying:
        raise RuntimeError(f"could not parse keygen output:\n{text}")
    return peer.group(1), verifying.group(1)


def wait_until(predicate, timeout, interval=0.05, description="condition"):
    deadline = time.monotonic() + timeout
    last = None
    while time.monotonic() < deadline:
        try:
            value = predicate()
            last = value
            if value:
                return value
        except Exception as error:  # diagnostics only; predicate failures are retried
            last = repr(error)
        time.sleep(interval)
    raise TimeoutError(f"timed out waiting for {description}; last={last!r}")


class Lab:
    def __init__(self, args, scenario):
        self.args = args
        self.scenario = scenario
        self.network = None
        self.names = []
        self.probes = []
        self.work = Path(tempfile.mkdtemp(prefix=f"ww-stock-lan-{scenario}-",
                                         dir=ROOT / ".context/tmp"))
        self.prefix = self.work.name
        self.ips = {}
        self.hosts = {}
        self.kubos = {}
        self.keys = self.work / "keys"
        self.keys.mkdir()
        self.records = {"scenario": scenario, "checks": {}}

    def cleanup(self):
        for probe in self.probes:
            try:
                probe.stop()
            except Exception:
                pass
        for name in reversed(self.names):
            docker("rm", "-fv", name, check=False)
        if self.network:
            docker("network", "rm", self.network, check=False)
        shutil.rmtree(self.work, ignore_errors=True)
        existing_containers = set(
            docker("ps", "-a", "--format", "{{.Names}}").stdout.splitlines())
        remaining_containers = [name for name in self.names if name in existing_containers]
        existing_networks = set(
            docker("network", "ls", "--format", "{{.Name}}").stdout.splitlines())
        network_remaining = (
            self.network if self.network in existing_networks else None
        )
        self.records["cleanup"] = {
            "containers_remaining": remaining_containers,
            "network_remaining": network_remaining,
            "work_removed": not self.work.exists(),
        }
        if remaining_containers or network_remaining or self.work.exists():
            raise RuntimeError(f"cleanup incomplete: {self.records['cleanup']}")

    def check_host_isolation(self, phase):
        phase_record = {}
        for side in ("a", "b"):
            host = self.hosts[side]
            routes = docker("exec", host, "ip", "route", "show").stdout
            if "default" in routes:
                raise RuntimeError(f"{host} has a default route: {routes}")
            external = json.loads(docker(
                "exec", host, "python3", "-c", EXTERNAL_PROBE).stdout)
            if any(not value.startswith("failed:101:") for value in external.values()):
                raise RuntimeError(f"{host} expected ENETUNREACH: {external}")
            ports = json.loads(docker(
                "inspect", "-f", "{{json .NetworkSettings.Ports}}", host).stdout)
            if ports not in (None, {}):
                raise RuntimeError(f"{host} published ports: {ports}")
            phase_record[side] = {
                "routes": routes,
                "external_connect": external,
                "published_ports": ports or {},
            }
        self.records.setdefault("host_isolation", {})[phase] = phase_record
        self.records["checks"]["host_isolation"] = "passed"

    def create_network(self):
        network = self.prefix + "-net"
        docker("network", "create", "--internal", network)
        self.network = network
        inspect = json.loads(docker(
            "network", "inspect", self.network).stdout)[0]
        self.records["network"] = {
            "name": self.network,
            "driver": inspect["Driver"],
            "internal": inspect["Internal"],
            "subnet": inspect["IPAM"]["Config"][0]["Subnet"],
        }
        if not inspect["Internal"] or inspect["Driver"] != "bridge":
            raise RuntimeError(f"network is not private internal bridge: {inspect}")

    def start(self):
        self.create_network()
        for side in ("a", "b"):
            path = self.keys / f"identity-{side}"
            result = docker(
                "run", "--rm", "--pull=never", "--network=none",
                "--entrypoint", "/usr/local/bin/ww",
                "-v", f"{self.args.ww.resolve(strict=True)}:/usr/local/bin/ww:ro",
                "-v", f"{self.keys}:/keys",
                self.args.image,
                "keygen", "--output", f"/keys/identity-{side}",
            )
            path.chmod(0o600)
            peer, verifying = parse_keygen_output(result.stdout + result.stderr)
            self.records[f"identity_{side}"] = {
                "path": f"/keys/identity-{side}",
                "peer_id": peer,
                "verifying_key": verifying,
                "sha256": sha256_file(path),
            }
            host = f"{self.prefix}-host-{side}"
            self.hosts[side] = host
            docker(
                "run", "-d", "--pull=never", "--name", host,
                "--network", self.network, "--cap-drop=ALL",
                "--cap-add=NET_ADMIN",
                "-v", f"{self.args.ww.resolve(strict=True)}:/usr/local/bin/ww:ro",
                "-v", f"{self.args.probe.resolve(strict=True)}:/probe:ro",
                "-v", f"{path}:/keys/identity-{side}:ro",
                "--entrypoint", "sh", self.args.image,
                "-c", "sleep 600",
            )
            self.names.append(host)
            docker("exec", host, "sh", "-c",
                   "mkdir -p /home/ww/.ww && chmod 700 /home/ww/.ww")
            ports = json.loads(docker(
                "inspect", "-f", "{{json .NetworkSettings.Ports}}", host).stdout)
            if ports not in (None, {}):
                raise RuntimeError(f"{host} published ports: {ports}")
            self.ips[side] = docker(
                "inspect", "-f",
                "{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}",
                host).stdout.strip()
        self.records["addresses"] = dict(self.ips)
        self.records["published_ports"] = "none"
        self.check_host_isolation("before_boot")
        for side in ("a", "b"):
            self.setup_tc(side)
        for side in ("a", "b"):
            self.setup_kubo(side)

    def setup_tc(self, side):
        host = self.hosts[side]
        peer = self.ips["b" if side == "a" else "a"]
        commands = [
            ["ip", "link", "set", "lo", "up"],
            ["tc", "qdisc", "add", "dev", "eth0", "clsact"],
            ["tc", "filter", "add", "dev", "eth0", "ingress", "protocol", "ip",
             "pref", "1", "flower", "ip_proto", "udp", "dst_port",
             str(GROUP_PORT), "action", "pass"],
            ["tc", "filter", "add", "dev", "eth0", "egress", "protocol", "ip",
             "pref", "1", "flower", "ip_proto", "udp", "dst_port",
             str(GROUP_PORT), "action", "pass"],
            ["tc", "filter", "add", "dev", "eth0", "ingress", "protocol", "ip",
             "pref", "2", "flower", "src_ip", peer + "/32",
             "ip_proto", "tcp", "dst_port", str(TCP_PORT),
             "tcp_flags", "0x02/0x12", "action", "pass"],
            ["tc", "filter", "add", "dev", "eth0", "ingress", "protocol", "ip",
             "pref", "3", "flower", "src_ip", peer + "/32",
             "ip_proto", "tcp", "dst_port", str(TCP_PORT),
             "action", "pass"],
            ["tc", "filter", "add", "dev", "eth0", "ingress", "protocol", "ip",
             "pref", "4", "flower", "src_ip", peer + "/32",
             "ip_proto", "udp", "dst_port", str(QUIC_PORT),
             "action", "pass"],
        ]
        for command in commands:
            docker("exec", host, *command)
        self.records[f"tc_filters_{side}"] = (
            "eth0 clsact: egress udp/8822; ingress udp/8822, tcp/43144 SYN, "
            f"tcp/43144, udp/43145 from {peer}")

    def setup_kubo(self, side):
        host = self.hosts[side]
        kubo = f"{self.prefix}-kubo-{side}"
        self.kubos[side] = kubo
        content = self.work / f"content-{side}"
        content.mkdir()
        (content / "payload.txt").write_text(f"wetware orbstack {side}\n")
        docker(
            "run", "-d", "--pull=never", "--name", kubo,
            "--network=container:" + host, "--tmpfs", "/data/ipfs",
            "-v", f"{self.args.fhs.resolve(strict=True)}:/fhs:ro",
            "-v", f"{content}:/content:ro",
            "--entrypoint", "sh", self.args.kubo_image, "-c", "sleep 600",
        )
        self.names.append(kubo)
        tmpfs = json.loads(docker(
            "inspect", "-f", "{{json .HostConfig.Tmpfs}}", kubo).stdout)
        if "/data/ipfs" not in (tmpfs or {}):
            raise RuntimeError(f"Kubo repo is not on tmpfs: {tmpfs}")
        setup = r"""
set -e
export IPFS_PATH=/data/ipfs
ipfs version --number > /tmp/version
ipfs init --profile=test >/dev/null
ipfs config Addresses.API /ip4/127.0.0.1/tcp/5001
ipfs config Addresses.Gateway /ip4/127.0.0.1/tcp/8080
ipfs config Addresses.Swarm '["/ip4/0.0.0.0/tcp/4001","/ip4/0.0.0.0/udp/4001/quic-v1"]' --json
ipfs config --json Bootstrap '[]'
ipfs config --json Discovery.MDNS.Enabled false
ipfs config --json Gateway.ExposeRoutingAPI true
ipfs config --json Peering.Peers '[]'
ipfs add -Qr --cid-version=1 --raw-leaves=true --hash=sha2-256 --chunker=size-262144 /fhs > /tmp/fhs.cid
ipfs add -Q --cid-version=1 --raw-leaves=true --hash=sha2-256 /content/payload.txt > /tmp/content.cid
ipfs pin ls --type=all > /tmp/pins
ipfs daemon --offline > /tmp/kubo.log 2>&1 &
for i in $(seq 1 150); do
  if ipfs --api=/ip4/127.0.0.1/tcp/5001 id > /tmp/id.json 2>/dev/null; then break; fi
  sleep 0.1
done
ipfs --api=/ip4/127.0.0.1/tcp/5001 id > /dev/null
ipfs --api=/ip4/127.0.0.1/tcp/5001 cat "$(cat /tmp/content.cid)" > /tmp/content.out
"""
        docker("exec", kubo, "sh", "-c", setup)
        version = docker("exec", kubo, "cat", "/tmp/version").stdout.strip()
        if version != "0.33.0":
            raise RuntimeError(f"unexpected pinned Kubo version {version!r}")
        root, content_cid = docker(
            "exec", kubo, "sh", "-c",
            "cat /tmp/fhs.cid; cat /tmp/content.cid").stdout.split()
        pins = docker("exec", kubo, "cat", "/tmp/pins").stdout.splitlines()
        if f"{root} recursive" not in pins:
            raise RuntimeError(f"stock FHS root not pinned in {kubo}")
        if f"{content_cid} recursive" not in pins:
            raise RuntimeError(f"local content not pinned in {kubo}")
        content_bytes = docker(
            "exec", kubo, "cat", "/tmp/content.out").stdout
        if content_bytes != f"wetware orbstack {side}\n":
            raise RuntimeError(f"preloaded content mismatch in {kubo}")
        info = json.loads(docker(
            "exec", kubo, "cat", "/tmp/id.json").stdout)
        listeners = (
            docker("exec", host, "ss", "-Hltn").stdout.splitlines()
            + docker("exec", host, "ss", "-Hlun").stdout.splitlines()
        )
        kubo_listeners = [
            line.strip() for line in listeners
            if ":4001" in line or ":5353" in line
        ]
        kubo_connections = [
            line.strip()
            for line in docker("exec", host, "ss", "-Htan").stdout.splitlines()
            if ":4001" in line
        ]
        if kubo_listeners or kubo_connections:
            raise RuntimeError(
                f"offline Kubo {side} exposed network state: "
                f"{kubo_listeners} {kubo_connections}")
        config = {
            "version": version,
            "offline_daemon": True,
            "tmpfs": tmpfs,
            "id_addresses": info.get("Addresses"),
            "network_listeners_4001_or_5353": kubo_listeners,
            "network_connections_4001": kubo_connections,
            "peer_id": info["ID"],
            "fhs_root": root,
            "content_cid": content_cid,
            "content_pins": pins,
            "mdns_enabled": docker(
                "exec", kubo, "ipfs", "config", "Discovery.MDNS.Enabled").stdout.strip(),
            "bootstrap": json.loads(docker(
                "exec", kubo, "ipfs", "config", "--json", "Bootstrap").stdout),
            "peering_peers": docker(
                "exec", kubo, "ipfs", "config", "Peering.Peers").stdout.strip(),
            "swarm": json.loads(docker(
                "exec", kubo, "ipfs", "config", "--json", "Addresses.Swarm").stdout),
            "api": docker(
                "exec", kubo, "ipfs", "config", "Addresses.API").stdout.strip(),
            "gateway": docker(
                "exec", kubo, "ipfs", "config", "Addresses.Gateway").stdout.strip(),
            "mdns_sockets": [
                line.strip()
                for line in docker("exec", host, "ss", "-Huan").stdout.splitlines()
                if ":5353" in line
            ],
        }
        if config["mdns_enabled"] != "false":
            raise RuntimeError(f"Kubo mDNS not disabled: {config}")
        if config["bootstrap"] != []:
            raise RuntimeError(f"Kubo bootstrap not empty: {config}")
        if config["mdns_sockets"]:
            raise RuntimeError(f"Kubo mDNS socket present: {config['mdns_sockets']}")
        self.records[f"kubo_{side}"] = config
        if side == "b":
            first = self.records["kubo_a"]
            if first["peer_id"] == info["ID"] or first["fhs_root"] != root:
                raise RuntimeError("expected separate Kubo identities and identical stock roots")
        self.records["stock_root"] = root

    def boot_host(self, side, listen, discover_args=(), discover_env=None,
                  inspect=True):
        host = self.hosts[side]
        root = self.records["stock_root"]
        env = {
            "HOME": "/home/ww",
            "WW_CWASM_DIR": "/home/ww/cwasm",
            "NO_COLOR": "1",
            "RUST_LOG": "info",
            "WW_LOG_FORMAT": "compact",
            "WW_EXECUTOR_THREADS": "1",
        }
        env.update(discover_env or {})
        command = [
            "/usr/local/bin/ww", "boot",
            "--root-cid", root,
            "--ipfs-url", "http://127.0.0.1:5001",
            "--ipns-routing-url", "http://127.0.0.1:8080",
            "--identity", f"/keys/identity-{side}",
            "--listen", listen,
            "--with-http-admin", "127.0.0.1:2026",
            "--http-listen", "127.0.0.1:2080",
            "--executor-threads", "1",
            *discover_args,
        ]
        exports = " ".join(f"{key}={shlex.quote(value)}" for key, value in env.items())
        script = (
            f"export {exports}\n"
            f"nohup {shlex.join(command)} > /tmp/ww.log 2>&1 &\n"
            "echo $! > /tmp/ww.pid\n"
        )
        started = time.monotonic()
        docker("exec", host, "sh", "-c", script)
        ready_at = None

        def ready_check():
            nonlocal ready_at
            ready = self.get_json(host, 2026, "/readyz")
            if ready.get("ready") is True:
                if ready_at is None:
                    ready_at = time.monotonic()
                return True
            return False

        wait_until(ready_check, timeout=90, description=f"{host} readyz")
        info = {
            "ready_at": ready_at,
            "ready_ms": round((ready_at - started) * 1000, 1),
            "command": command,
            "environment": env,
        }
        if inspect:
            info.update(self.inspect_host(side))
        return info

    def inspect_host(self, side):
        host = self.hosts[side]
        root = self.records["stock_root"]
        version = self.get_json(host, 2026, "/version")
        peer_id = self.get_text(host, 2026, "/host/id").strip()
        status = self.get_json(host, 2080, "/status")
        if version.get("kernel_effective_root") != root:
            raise RuntimeError(f"{host} effective root mismatch: {version}")
        if peer_id != self.records[f"identity_{side}"]["peer_id"]:
            raise RuntimeError(f"{host} peer id mismatch: {peer_id}")
        if status.get("peer_id") != peer_id:
            raise RuntimeError(f"{host} status peer mismatch: {status}")
        return {
            "version": version,
            "peer_id": peer_id,
            "status_at_inspect": status,
        }

    def get_text(self, host, port, path):
        script = (
            "import urllib.request; "
            f"print(urllib.request.urlopen('http://127.0.0.1:{port}{path}',"
            " timeout=2).read().decode())"
        )
        return docker("exec", host, "python3", "-c", script).stdout

    def get_json(self, host, port, path):
        return json.loads(self.get_text(host, port, path))

    def status(self, side):
        return self.get_json(self.hosts[side], 2080, "/status")

    def peer_count(self, side):
        return self.status(side)["peer_count"]

    def tc_counts(self, side):
        host = self.hosts[side]
        prefs = {
            "ingress": {
                1: ("multicast_rx_bytes", "multicast_rx_pkts"),
                2: ("tcp_syn_bytes", "tcp_syn_pkts"),
                3: ("tcp_bytes", "tcp_pkts"),
                4: ("quic_bytes", "quic_pkts"),
            },
            "egress": {1: ("multicast_tx_bytes", "multicast_tx_pkts")},
        }
        result = {}
        for direction, mapping in prefs.items():
            text = docker(
                "exec", host, "tc", "-s", "filter", "show", "dev", "eth0",
                direction).stdout
            current = None
            for line in text.splitlines():
                match = re.search(r"filter .*pref (\d+)", line)
                if match:
                    current = int(match.group(1))
                match = re.search(r"Sent (\d+) bytes (\d+) pkt", line)
                if match and current in mapping:
                    byte_key, packet_key = mapping[current]
                    result[byte_key] = int(match.group(1))
                    result[packet_key] = int(match.group(2))
        expected = {
            key for mapping in prefs.values()
            for pair in mapping.values()
            for key in pair
        }
        missing = expected - set(result)
        if missing:
            raise RuntimeError(f"missing tc counters on {side}: {missing}; {result}")
        return result

    def tc_delta(self, before, after):
        return {key: after[key] - before[key] for key in after}

    def multicast_sockets(self, side):
        return [
            line.strip()
            for line in docker(
                "exec", self.hosts[side], "ss", "-Huan").stdout.splitlines()
            if f":{GROUP_PORT}" in line
        ]

    def established_between(self, side):
        peer = self.ips["b" if side == "a" else "a"]
        return [
            line.strip()
            for line in docker(
                "exec", self.hosts[side], "ss", "-Htn", "state",
                "established").stdout.splitlines()
            if peer in line
        ]

    def probe(self, side):
        probe = Probe(self.hosts[side])
        self.probes.append(probe)
        _, ready = probe.wait_event("probe_ready", timeout=15)
        probe.transport_peer_id = ready.get("transport_peer_id")
        if not probe.transport_peer_id:
            raise RuntimeError(f"probe {side} did not report transport peer id: {ready}")
        return probe

    def check_kubo_mdns_control(self):
        for side in ("a", "b"):
            config = self.records[f"kubo_{side}"]
            if (config["mdns_enabled"] != "false"
                    or config["bootstrap"] != []
                    or config["peering_peers"] != "[]"
                    or config["id_addresses"] not in (None, [], {})
                    or not config["offline_daemon"]
                    or config["network_listeners_4001_or_5353"]
                    or config["network_connections_4001"]):
                raise RuntimeError(f"offline Kubo isolation failed: {config}")
            listeners = (
                docker("exec", self.hosts[side], "ss", "-Hltn").stdout.splitlines()
                + docker("exec", self.hosts[side], "ss", "-Hlun").stdout.splitlines()
            )
            exposed = [
                line.strip() for line in listeners
                if ":4001" in line or ":5353" in line
            ]
            if exposed:
                raise RuntimeError(f"Kubo {side} network socket appeared: {exposed}")
        self.records["kubo_network_isolation"] = (
            "offline Kubo daemons: no 4001/5353 listeners or connections; "
            "no bootstrap/peering; mDNS disabled; loopback API/content only"
        )


class Probe:
    def __init__(self, host):
        self.host = host
        self.popen = subprocess.Popen(
            ["docker", "exec", "-i", host, "/probe", "--exact", PROBE_TEST,
             "--ignored", "--nocapture"],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT, text=True, bufsize=1,
        )
        self.lines = []
        self.events = []
        self.errors = []
        self.lock = threading.Condition()
        self.reader = threading.Thread(target=self._read, daemon=True)
        self.reader.start()

    def _read(self):
        for line in self.popen.stdout:
            line = line.rstrip("\n")
            with self.lock:
                self.lines.append(line)
                if line.startswith("PROBE "):
                    try:
                        event = json.loads(line[6:])
                        self.events.append(event)
                        if event.get("event") == "error":
                            self.errors.append(event)
                    except json.JSONDecodeError:
                        pass
                self.lock.notify_all()

    def send(self, text):
        self.popen.stdin.write(text + "\n")
        self.popen.stdin.flush()

    def wait_event(self, event, after=0, timeout=20):
        deadline = time.monotonic() + timeout
        with self.lock:
            while True:
                for index in range(after, len(self.events)):
                    if self.events[index].get("event") == "error":
                        raise RuntimeError(f"probe on {self.host}: {self.events[index]}")
                    if self.events[index].get("event") == event:
                        return index, dict(self.events[index])
                if self.popen.poll() is not None:
                    raise RuntimeError(
                        f"probe on {self.host} exited {self.popen.returncode}: "
                        f"{self.lines[-20:]}")
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    raise TimeoutError(
                        f"probe on {self.host} timed out waiting for {event}: "
                        f"{self.lines[-20:]}")
                self.lock.wait(remaining)

    def command(self, line, event, timeout=20):
        mark = len(self.events)
        started = time.monotonic()
        self.send(line)
        _, value = self.wait_event(event, after=mark, timeout=timeout)
        value["_driver_ms"] = round((time.monotonic() - started) * 1000, 1)
        return value

    def stop(self):
        if self.popen.poll() is None:
            try:
                self.send("EXIT")
            except (BrokenPipeError, OSError):
                pass
            try:
                self.popen.wait(timeout=10)
            except subprocess.TimeoutExpired:
                self.popen.kill()
                self.popen.wait(timeout=5)
        self.reader.join(timeout=5)
        if self.popen.returncode != 0:
            raise RuntimeError(
                f"probe on {self.host} exited {self.popen.returncode}: {self.lines[-10:]}")
        if self.errors:
            raise RuntimeError(f"probe on {self.host} errors: {self.errors}")


def find_peer_ids(result):
    return [
        record["peer_id"]
        for record in result.get("records", [])
    ]


def require_provider(result, peer_id, ip, suffix):
    if result.get("count") != 1 or find_peer_ids(result) != [peer_id]:
        raise RuntimeError(f"expected one provider record for {peer_id}: {result}")
    # Only use a returned address. Docker metadata checks its attribution.
    for address in result["records"][0]["addrs"]:
        if address == f"/ip4/{ip}{suffix}/p2p/{peer_id}":
            return address.split("/p2p/")[0]
    raise RuntimeError(f"missing LAN provider address for {peer_id}: {result}")


def run_network_probe(args):
    lab = Lab(args, "probe")
    record = lab.records
    try:
        lab.create_network()
        script = lab.work / "mcast.py"
        script.write_text(MCAST_SCRIPT)
        ips = {}
        for side in ("a", "b"):
            name = f"{lab.prefix}-{side}"
            docker(
                "run", "-d", "--pull=never", "--name", name,
                "--network", lab.network, "--cap-drop=ALL",
                "--entrypoint", "sh", args.image, "-c", "sleep 120",
            )
            lab.names.append(name)
            lab.hosts[side] = name
            docker("cp", str(script), f"{name}:/mcast.py")
            ips[side] = docker(
                "inspect", "-f",
                "{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}",
                name).stdout.strip()
        lab.check_host_isolation("probe")
        processes = {}
        for side in ("a", "b"):
            processes[side] = subprocess.Popen(
                ["docker", "exec", "-i", lab.hosts[side],
                 "python3", "-u", "/mcast.py",
                 ips[side], ips["b" if side == "a" else "a"], GROUP, str(GROUP_PORT)],
                stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                stderr=subprocess.STDOUT, text=True, bufsize=1,
            )
        for side in ("a", "b"):
            line = processes[side].stdout.readline().strip()
            if line != "READY":
                raise RuntimeError(f"multicast probe {side} did not ready: {line!r}")
        for side in ("a", "b"):
            processes[side].stdin.write("GO\n")
            processes[side].stdin.flush()
        multicast = {}
        for side in ("a", "b"):
            line = processes[side].stdout.readline().strip()
            if not line.startswith("RESULT "):
                rest = processes[side].stdout.read()
                raise RuntimeError(f"multicast probe {side} failed: {line!r}\n{rest}")
            multicast[side] = json.loads(line[7:])
            processes[side].wait(timeout=10)
        record["multicast"] = multicast
        for side in ("a", "b"):
            peer = ips["b" if side == "a" else "a"]
            result = multicast[side]
            if result["received_count"] != 3:
                raise RuntimeError(f"multicast {side} received {result}")
            for item in result["received"]:
                if (item["src"] != peer or item["dst"] != GROUP
                        or item["ttl"] != 1 or item["incoming_ifindex"] != result["ifindex"]
                        or not item["payload"].startswith(peer + "-")):
                    raise RuntimeError(f"unexpected multicast datagram at {side}: {item}")
        record["checks"] = {
            "multicast_both_ways": "passed",
            "no_external_routing": "passed",
            "no_published_ports": "passed",
        }
        record["status"] = "passed"
        return record
    finally:
        lab.cleanup()


def run_transport_scenario(args, scenario, listen, probe_address):
    lab = Lab(args, scenario)
    record = lab.records
    record["listen"] = listen
    try:
        lab.start()
        if scenario == "opt_out":
            return run_opt_out(lab, record)
        host_a = lab.boot_host("a", listen)
        host_a.pop("ready_at", None)
        record["host_a"] = host_a
        probe_a = lab.probe("a")
        connected_a = probe_a.command(
            f"CONNECT {probe_address} /keys/identity-a", "connected")
        record["probe_a_connected"] = connected_a
        record["probe_a_transport_peer_id"] = probe_a.transport_peer_id
        if connected_a["peer_id"] != record["identity_a"]["peer_id"]:
            raise RuntimeError(f"probe A peer mismatch: {connected_a}")
        if not connected_a.get("has_vat_dialer"):
            raise RuntimeError(f"owner session lacks VatClient: {connected_a}")
        record["probe_a_stat"] = probe_a.command("STAT", "stat")
        cid_a = record["kubo_a"]["content_cid"]
        cid_b = record["kubo_b"]["content_cid"]
        record["provider_before_contact"] = probe_a.command(
            f"PROVIDE {cid_a}", "provided")
        record["before_b"] = {
            "status_a": lab.status("a"),
            "tc_a": lab.tc_counts("a"),
            "tc_b": lab.tc_counts("b"),
        }
        if record["before_b"]["status_a"]["peer_count"] != 1:
            raise RuntimeError(
                f"unexpected Host A baseline before B: {record['before_b']}")
        for side in ("a", "b"):
            before_tc = record["before_b"][f"tc_{side}"]
            if any(before_tc[key] for key in
                   ("tcp_syn_pkts", "tcp_pkts", "quic_pkts")):
                raise RuntimeError(
                    f"pre-contact peer traffic on {side}: {before_tc}")
        host_b = lab.boot_host("b", listen, inspect=False)
        cold_started = host_b.pop("ready_at")
        record["host_b"] = host_b

        def cold_ready():
            a_count = lab.peer_count("a")
            b_count = lab.peer_count("b")
            tc_a = lab.tc_counts("a")
            tc_b = lab.tc_counts("b")
            peer_traffic = (
                tc_a["tcp_syn_pkts"] + tc_a["tcp_pkts"] + tc_a["quic_pkts"]
                + tc_b["tcp_syn_pkts"] + tc_b["tcp_pkts"] + tc_b["quic_pkts"]
            )
            if a_count >= 2 and b_count >= 1 and peer_traffic > 0:
                return True
            return False

        wait_until(cold_ready, timeout=20, interval=0.05,
                   description="cold Host contact")
        contact_at = time.monotonic()
        cold_contact_ms = round((contact_at - cold_started) * 1000, 1)
        host_b.update(lab.inspect_host("b"))
        record["host_b"] = host_b
        cold_a, cold_b = lab.tc_counts("a"), lab.tc_counts("b")
        record["cold_discovery"] = {
            "contact_ms_from_b_ready": cold_contact_ms,
            "contact_observation": (
                "observed upper bound from first /readyz observation; includes "
                "50 ms polling and status/tc query latency"
            ),
            "status_a": lab.status("a"),
            "status_b": lab.status("b"),
            "tc_a": cold_a,
            "tc_b": cold_b,
            "tc_delta_a": lab.tc_delta(record["before_b"]["tc_a"], cold_a),
            "tc_delta_b": lab.tc_delta(record["before_b"]["tc_b"], cold_b),
        }
        cold = record["cold_discovery"]
        if (cold["status_a"]["peer_count"], cold["status_b"]["peer_count"]) != (2, 1):
            raise RuntimeError(f"unexpected cold Host peer counts: {cold}")
        delta_a = record["cold_discovery"]["tc_delta_a"]
        delta_b = record["cold_discovery"]["tc_delta_b"]
        combined = {key: delta_a[key] + delta_b[key] for key in delta_a}
        transports = []
        if combined["tcp_syn_pkts"] > 0 or combined["tcp_pkts"] > 0:
            transports.append("tcp")
        if combined["quic_pkts"] > 0:
            transports.append("quic")
        record["cold_discovery"]["traffic_transports"] = transports
        record["cold_discovery"]["established_between_a"] = lab.established_between("a")
        for delta in (delta_a, delta_b):
            if not delta["multicast_tx_pkts"] or not delta["multicast_rx_pkts"]:
                raise RuntimeError(f"missing cold multicast: {delta}")
        if scenario == "tcp":
            if not record["cold_discovery"]["established_between_a"] or not combined["tcp_syn_pkts"]:
                raise RuntimeError("no established cold TCP connection or SYN")
            if transports != ["tcp"] or combined["quic_pkts"] != 0:
                raise RuntimeError(f"TCP control saw other transport: {combined}")
        elif scenario == "quic":
            if transports != ["quic"] or combined["tcp_syn_pkts"] != 0 or combined["tcp_pkts"] != 0:
                raise RuntimeError(f"QUIC control saw TCP: {combined}")
        elif not transports:
            raise RuntimeError(f"dual scenario saw no transport traffic: {combined}")
        record["checks"]["cold_discovery"] = "passed"
        record["checks"]["transport_control"] = "passed"

        probe_b = lab.probe("b")
        connected_b = probe_b.command(
            f"CONNECT {probe_address} /keys/identity-b", "connected")
        record["probe_b_connected"] = connected_b
        record["probe_b_transport_peer_id"] = probe_b.transport_peer_id
        if connected_b["peer_id"] != record["identity_b"]["peer_id"]:
            raise RuntimeError(f"probe B peer mismatch: {connected_b}")
        if len({probe_a.transport_peer_id, probe_b.transport_peer_id,
                connected_a["peer_id"], connected_b["peer_id"]}) != 4:
            raise RuntimeError("probe transport peers are not distinct from Host identities")
        if not connected_b.get("has_vat_dialer"):
            raise RuntimeError(f"owner session lacks VatClient: {connected_b}")
        record["probe_b_stat"] = probe_b.command("STAT", "stat")
        record["status_after_probes"] = {
            "a": lab.status("a"),
            "b": lab.status("b"),
        }
        if any(status["peer_count"] != 2 for status in record["status_after_probes"].values()):
            raise RuntimeError(f"unexpected peers after owner login: {record['status_after_probes']}")
        a_hex = connected_a["peer_hex"]
        b_hex = connected_b["peer_hex"]
        call_suffix = (
            f"/udp/{QUIC_PORT}/quic-v1"
            if scenario == "quic" else f"/tcp/{TCP_PORT}"
        )
        record["call_target_transport"] = "quic" if scenario == "quic" else "tcp"

        before_lookups = {side: lab.tc_counts(side) for side in ("a", "b")}
        found_before = probe_b.command(f"FIND {cid_a} 4", "found")
        record["provider_before_contact_found"] = found_before
        target_a = require_provider(
            found_before, record["identity_a"]["peer_id"], lab.ips["a"], call_suffix)
        record["provider_after_contact_provide"] = probe_b.command(
            f"PROVIDE {cid_b}", "provided")
        found_after = probe_a.command(f"FIND {cid_b} 4", "found")
        record["provider_after_contact_found"] = found_after
        target_b = require_provider(
            found_after, record["identity_b"]["peer_id"], lab.ips["b"], call_suffix)
        record["call_targets"] = {"a": target_a, "b": target_b}
        tc_after_lookups = {"a": lab.tc_counts("a"), "b": lab.tc_counts("b")}
        record["provider_lookup_before_down_traffic_delta"] = {
            "a": lab.tc_delta(before_lookups["a"], tc_after_lookups["a"]),
            "b": lab.tc_delta(before_lookups["b"], tc_after_lookups["b"]),
        }
        record["checks"]["provider_lookup"] = "passed"

        # A concurrent dial can reject Connect before a stream is opened.
        # Never count that rejection as evidence that the protocol is absent.
        record["pre_service_dial_conflicts"] = []
        for attempt in range(4):
            pre_service = probe_b.command(
                f"CALL {a_hex} {target_a} {PROTOCOL} authorized", "call")
            error = pre_service.get("error", "")
            if not (error.startswith("target connect failed:") and "PeerCondition::NotDialing" in error):
                break
            record["pre_service_dial_conflicts"].append(pre_service)
            time.sleep(0.25)
        record["pre_service_call"] = pre_service
        if (pre_service.get("outcome") != "error"
                or "does not support /ww/0.1.0/vat/challenge" not in pre_service.get("error", "")):
            raise RuntimeError(f"expected unsupported challenge protocol before publication: {pre_service}")
        record["checks"]["no_automatic_authority"] = "passed"
        pre_service_counts = {
            "a": probe_a.command("COUNT", "count")["calls"],
            "b": probe_b.command("COUNT", "count")["calls"],
        }
        if pre_service_counts != {"a": 0, "b": 0}:
            raise RuntimeError(
                f"challenge executed before service publication: {pre_service_counts}")
        record["challenge_counts_before_service"] = pre_service_counts
        wait_until(
            lambda: lab.peer_count("a") == 3 and lab.peer_count("b") == 2,
            timeout=5, description="pre-service direct client connection")
        record["attribution_after_pre_service"] = {
            "status_a": lab.status("a"),
            "status_b": lab.status("b"),
            "probe_transport_peer_ids": {
                "a": probe_a.transport_peer_id,
                "b": probe_b.transport_peer_id,
            },
            "target_a": target_a,
        }

        record["serve_a"] = probe_a.command(
            f"SERVE {connected_b['public_key']}", "service_ready")
        record["serve_b"] = probe_b.command(
            f"SERVE {connected_a['public_key']}", "service_ready")
        call_ba = probe_b.command(
            f"CALL {a_hex} {target_a} {PROTOCOL} authorized", "call")
        if call_ba.get("outcome") != "granted" or call_ba.get("peer_hex") != a_hex:
            raise RuntimeError(f"B->A authorized call failed: {call_ba}")
        call_ab = probe_a.command(
            f"CALL {b_hex} {target_b} {PROTOCOL} authorized", "call")
        if call_ab.get("outcome") != "granted" or call_ab.get("peer_hex") != b_hex:
            raise RuntimeError(f"A->B authorized call failed: {call_ab}")
        counts = {
            "a": probe_a.command("COUNT", "count")["calls"],
            "b": probe_b.command("COUNT", "count")["calls"],
        }
        if counts != {"a": 1, "b": 1}:
            raise RuntimeError(f"unexpected challenge counts: {counts}")
        wait_until(
            lambda: lab.peer_count("a") == 3 and lab.peer_count("b") == 3,
            timeout=5, description="authorized direct client connections")
        call_status = {"a": lab.status("a"), "b": lab.status("b")}
        if (call_status["a"]["peer_count"] != 3
                or call_status["b"]["peer_count"] != 3):
            raise RuntimeError(
                f"authorized calls changed unique peer attribution: {call_status}")
        record["authorized_calls"] = {
            "b_to_a": call_ba,
            "a_to_b": call_ab,
            "challenge_counts": counts,
            "peer_counts_after": call_status,
            "established_between_after": {
                "a": lab.established_between("a"),
                "b": lab.established_between("b"),
            },
            "mechanism": (
                "separate probe libp2p client stream to provider-record address; "
                "production Terminal login uses Host identity signer"
            ),
            "probe_transport_peer_ids": {
                "a": probe_a.transport_peer_id,
                "b": probe_b.transport_peer_id,
            },
            "targets_from_provider_records": {"a": target_a, "b": target_b},
        }
        record["checks"]["authorized_calls_both_ways"] = "passed"
        record["checks"]["call_attribution"] = "passed"

        denied_ba = probe_b.command(
            f"CALL {a_hex} {target_a} {PROTOCOL} unauthorized", "call")
        denied_ab = probe_a.command(
            f"CALL {b_hex} {target_b} {PROTOCOL} unauthorized", "call")
        if (denied_ba.get("status") != "Denied"
                or denied_ab.get("status") != "Denied"):
            raise RuntimeError(f"unauthorized call not denied: {denied_ba} {denied_ab}")
        counts_after_denial = {
            "a": probe_a.command("COUNT", "count")["calls"],
            "b": probe_b.command("COUNT", "count")["calls"],
        }
        if counts_after_denial != counts:
            raise RuntimeError(
                f"denied call changed challenge count: {counts_after_denial}")
        # Only the negative login control needs the opposite key.
        for side, other in (("a", "b"), ("b", "a")):
            with (lab.keys / f"identity-{other}").open("rb") as key:
                subprocess.run(
                    ["docker", "exec", "-i", lab.hosts[side], "sh", "-c",
                     "umask 077; cat > /tmp/other-owner"],
                    stdin=key, check=True, timeout=10)
            digest = docker("exec", lab.hosts[side], "sha256sum", "/tmp/other-owner")
            if digest.stdout.split()[0] != record[f"identity_{other}"]["sha256"]:
                raise RuntimeError("cross-owner key copy mismatch")
        terminal_denied_a = probe_a.command(
            "TERMINAL_DENY /tmp/other-owner", "terminal_denied")
        terminal_denied_b = probe_b.command(
            "TERMINAL_DENY /tmp/other-owner", "terminal_denied")
        if (terminal_denied_a.get("status") != "Denied"
                or terminal_denied_a.get("has_session")
                or terminal_denied_b.get("status") != "Denied"
                or terminal_denied_b.get("has_session")):
            raise RuntimeError(
                f"owner Terminal did not deny cross key: "
                f"{terminal_denied_a} {terminal_denied_b}")
        record["denial"] = {
            "vat_b_to_a": denied_ba,
            "vat_a_to_b": denied_ab,
            "owner_terminal_a_with_b_key": terminal_denied_a,
            "owner_terminal_b_with_a_key": terminal_denied_b,
            "challenge_counts_after": counts_after_denial,
        }
        record["checks"]["denial"] = "passed"
        lab.check_kubo_mdns_control()

        before_down = {
            "tc_a": lab.tc_counts("a"),
            "tc_b": lab.tc_counts("b"),
            "status_a": lab.status("a"),
            "status_b": lab.status("b"),
            "established_a": lab.established_between("a"),
            "established_b": lab.established_between("b"),
            "multicast_sockets_b": lab.multicast_sockets("b"),
        }
        if (before_down["status_a"]["peer_count"] != 3
                or before_down["status_b"]["peer_count"] != 3):
            raise RuntimeError(f"unexpected pre-partition peer counts: {before_down}")
        if not before_down["multicast_sockets_b"]:
            raise RuntimeError("Host B discovery socket absent before link down")
        down_started = time.monotonic()
        docker("exec", lab.hosts["b"], "ip", "link", "set", "eth0", "down")
        link_down_command_ms = round((time.monotonic() - down_started) * 1000, 1)
        wait_until(
            lambda: not lab.multicast_sockets("b"),
            timeout=LINK_DOWN_TIMEOUT,
            description="Host B discovery socket absent after link down")
        socket_absent_observed_ms = round(
            (time.monotonic() - down_started) * 1000, 1)
        ss_k_started = time.monotonic()
        for side in ("a", "b"):
            peer = lab.ips["b" if side == "a" else "a"]
            docker("exec", lab.hosts[side], "ss", "-K", "dst", peer)
        ss_k_command_ms = round((time.monotonic() - ss_k_started) * 1000, 1)
        time.sleep(0.4)
        after_down = {
            "tc_a": lab.tc_counts("a"),
            "tc_b": lab.tc_counts("b"),
            "status_a": lab.status("a"),
            "status_b": lab.status("b"),
            "established_a": lab.established_between("a"),
            "established_b": lab.established_between("b"),
            "multicast_sockets_b": lab.multicast_sockets("b"),
            "link_state_b": docker(
                "exec", lab.hosts["b"], "ip", "-4", "addr", "show", "dev",
                "eth0").stdout,
        }
        down_counts = tuple(after_down[f"status_{side}"]["peer_count"] for side in ("a", "b"))
        if after_down["established_a"] or after_down["established_b"]:
            raise RuntimeError(
                f"TCP sockets remained after controlled teardown: {after_down}")
        record["link_loss"] = {
            "multicast_socket_present_before": True,
            "multicast_socket_absent_observed_ms": socket_absent_observed_ms,
            "multicast_socket_absent_timing_note": (
                "upper bound from link-down command start to first observed "
                "absence; includes link-down command and ss exec latency"
            ),
            "link_down_command_ms": link_down_command_ms,
            "ss_k_command_ms": ss_k_command_ms,
            "before": before_down,
            "after": after_down,
            "only_local_probes_remain": down_counts == (1, 1),
            "cold_traffic_transports": transports,
            "client_call_target_transport": record["call_target_transport"],
            "after_down_tcp_established": {
                "a": after_down["established_a"],
                "b": after_down["established_b"],
            },
        }
        # In dual mode packet counts cannot identify which logical peer remained.
        allowed_counts = {
            "tcp": {(1, 1)},
            "quic": {(3, 3)},
            "dual": {(1, 1), (2, 2), (3, 3)},
        }
        if down_counts not in allowed_counts[scenario]:
            raise RuntimeError(f"unexpected {scenario} peer counts during loss: {down_counts}")
        record["checks"]["link_loss"] = "passed"

        up_started = time.monotonic()
        docker("exec", lab.hosts["b"], "ip", "link", "set", "eth0", "up")
        wait_until(
            lambda: bool(lab.multicast_sockets("b")),
            timeout=LINK_DOWN_TIMEOUT,
            description="Host B discovery socket restored")
        def rediscovered():
            if lab.peer_count("a") < 2 or lab.peer_count("b") < 2:
                return False
            tc_b = lab.tc_counts("b")
            tc_a = lab.tc_counts("a")
            return (tc_b["multicast_tx_pkts"] > after_down["tc_b"]["multicast_tx_pkts"]
                    and tc_a["multicast_rx_pkts"] > after_down["tc_a"]["multicast_rx_pkts"])

        wait_until(rediscovered, timeout=RECOVERY_TIMEOUT, interval=0.1,
                   description="peer counts and multicast after restoration")
        recovered_ms = round((time.monotonic() - up_started) * 1000, 1)
        restored_sockets_b = lab.multicast_sockets("b")
        if not restored_sockets_b:
            raise RuntimeError("Host B discovery socket not restored")
        time.sleep(0.4)
        after_up = {
            "tc_a": lab.tc_counts("a"),
            "tc_b": lab.tc_counts("b"),
            "status_a": lab.status("a"),
            "status_b": lab.status("b"),
            "established_a": lab.established_between("a"),
            "established_b": lab.established_between("b"),
            "multicast_sockets_b": restored_sockets_b,
        }
        found_recovered = None
        for _ in range(20):
            found_recovered = probe_b.command(f"FIND {cid_a} 4", "found")
            if find_peer_ids(found_recovered) == [record["identity_a"]["peer_id"]]:
                break
            time.sleep(0.25)
        target_a2 = require_provider(
            found_recovered, record["identity_a"]["peer_id"], lab.ips["a"], call_suffix)
        found_recovered_b = None
        for _ in range(20):
            found_recovered_b = probe_a.command(f"FIND {cid_b} 4", "found")
            if find_peer_ids(found_recovered_b) == [record["identity_b"]["peer_id"]]:
                break
            time.sleep(0.25)
        target_b2 = require_provider(
            found_recovered_b, record["identity_b"]["peer_id"], lab.ips["b"], call_suffix)
        before_calls = {
            "tc_a": lab.tc_counts("a"),
            "tc_b": lab.tc_counts("b"),
        }
        provider_delta_a = lab.tc_delta(after_up["tc_a"], before_calls["tc_a"])
        provider_delta_b = lab.tc_delta(after_up["tc_b"], before_calls["tc_b"])
        call_ba2 = probe_b.command(
            f"CALL {a_hex} {target_a2} {PROTOCOL} authorized", "call")
        if call_ba2.get("outcome") != "granted" or call_ba2.get("peer_hex") != a_hex:
            raise RuntimeError(f"B->A call failed after recovery: {call_ba2}")
        call_ab2 = probe_a.command(
            f"CALL {b_hex} {target_b2} {PROTOCOL} authorized", "call")
        if call_ab2.get("outcome") != "granted" or call_ab2.get("peer_hex") != b_hex:
            raise RuntimeError(f"A->B call failed after recovery: {call_ab2}")
        wait_until(
            lambda: lab.peer_count("a") == 3 and lab.peer_count("b") == 3,
            timeout=5, description="recovered direct client connections")
        counts_recovered = {
            "a": probe_a.command("COUNT", "count")["calls"],
            "b": probe_b.command("COUNT", "count")["calls"],
        }
        if counts_recovered != {"a": 2, "b": 2}:
            raise RuntimeError(
                f"unexpected recovered challenge counts: {counts_recovered}")
        after_calls = {
            "tc_a": lab.tc_counts("a"),
            "tc_b": lab.tc_counts("b"),
            "status_a": lab.status("a"),
            "status_b": lab.status("b"),
        }
        if (after_calls["status_a"]["peer_count"] != 3
                or after_calls["status_b"]["peer_count"] != 3):
            raise RuntimeError(
                f"recovered calls changed unique peer attribution: {after_calls}")
        traffic_delta_a = lab.tc_delta(before_calls["tc_a"], after_calls["tc_a"])
        traffic_delta_b = lab.tc_delta(before_calls["tc_b"], after_calls["tc_b"])
        setup_delta_a = lab.tc_delta(after_down["tc_a"], after_up["tc_a"])
        setup_delta_b = lab.tc_delta(after_down["tc_b"], after_up["tc_b"])
        total_tcp = (traffic_delta_a["tcp_pkts"] + traffic_delta_b["tcp_pkts"])
        total_quic = (traffic_delta_a["quic_pkts"] + traffic_delta_b["quic_pkts"])
        total_syn = (traffic_delta_a["tcp_syn_pkts"] + traffic_delta_b["tcp_syn_pkts"])
        if (setup_delta_a["multicast_tx_pkts"]
                + setup_delta_b["multicast_tx_pkts"] <= 0
                or setup_delta_a["multicast_rx_pkts"]
                + setup_delta_b["multicast_rx_pkts"] <= 0):
            raise RuntimeError(
                f"no post-restore multicast traffic: {setup_delta_a} {setup_delta_b}")
        if scenario == "tcp":
            if (setup_delta_a["quic_pkts"] + setup_delta_b["quic_pkts"]) != 0:
                raise RuntimeError(
                    f"TCP discovery setup saw QUIC: {setup_delta_a} {setup_delta_b}")
            if (setup_delta_a["tcp_syn_pkts"]
                    + setup_delta_b["tcp_syn_pkts"]) <= 0:
                raise RuntimeError(
                    f"TCP discovery did not redial after restoration: "
                    f"{setup_delta_a} {setup_delta_b}")
            if total_quic != 0 or total_tcp <= 0:
                raise RuntimeError(
                    f"TCP call recovery used wrong transport: {traffic_delta_a} {traffic_delta_b}")
        elif scenario == "quic":
            for delta in (setup_delta_a, setup_delta_b):
                if delta["tcp_pkts"] != 0 or delta["tcp_syn_pkts"] != 0:
                    raise RuntimeError(
                        f"QUIC recovery setup used TCP: {setup_delta_a} {setup_delta_b}")
            if total_tcp != 0 or total_syn != 0 or total_quic <= 0:
                raise RuntimeError(
                    f"QUIC call recovery used TCP: {traffic_delta_a} {traffic_delta_b}")
        elif total_tcp + total_quic <= 0:
            raise RuntimeError(
                f"dual calls observed no traffic after recovery: "
                f"{traffic_delta_a} {traffic_delta_b}")
        record["recovery"] = {
            "recovered_ms": recovered_ms,
            "after_up": after_up,
            "provider_found": found_recovered,
            "reverse_provider_found": found_recovered_b,
            "provider_targets_after_up": {"a": target_a2, "b": target_b2},
            "calls": {"b_to_a": call_ba2, "a_to_b": call_ab2},
            "challenge_counts": counts_recovered,
            "cold_traffic_transports": transports,
            "client_call_target_transport": record["call_target_transport"],
            "multicast_sockets_b_after_up": restored_sockets_b,
            "recovery_setup_traffic_delta": {
                "a": setup_delta_a,
                "b": setup_delta_b,
            },
            "provider_lookup_traffic_delta": {
                "a": provider_delta_a,
                "b": provider_delta_b,
            },
            "call_traffic_delta": {
                "a": traffic_delta_a,
                "b": traffic_delta_b,
            },
            "final_status": after_calls,
        }
        lab.check_kubo_mdns_control()
        lab.check_host_isolation("after")
        record["checks"]["recovery"] = "passed"
        record["checks"]["kubo_mdns_off_control"] = "passed"
        for probe in (probe_a, probe_b):
            probe.stop()
        record["probe_errors"] = {
            "a": probe_a.errors,
            "b": probe_b.errors,
        }
        record["status"] = "passed"
        return record
    finally:
        lab.cleanup()


def run_opt_out(lab, record):
    host_a = lab.boot_host("a", "/ip4/0.0.0.0/tcp/43144,/ip4/0.0.0.0/udp/43145/quic-v1",
                           discover_args=["--discover", "off"])
    host_b = lab.boot_host("b", "/ip4/0.0.0.0/tcp/43144,/ip4/0.0.0.0/udp/43145/quic-v1",
                           discover_env={"WW_DISCOVER": "off"})
    host_a.pop("ready_at", None)
    host_b.pop("ready_at", None)
    record["host_a"] = host_a
    record["host_b"] = host_b
    before = {
        "tc_a": lab.tc_counts("a"),
        "tc_b": lab.tc_counts("b"),
        "status_a": lab.status("a"),
        "status_b": lab.status("b"),
        "sockets_a": lab.multicast_sockets("a"),
        "sockets_b": lab.multicast_sockets("b"),
    }
    time.sleep(lab.args.observation_seconds)
    after = {
        "tc_a": lab.tc_counts("a"),
        "tc_b": lab.tc_counts("b"),
        "status_a": lab.status("a"),
        "status_b": lab.status("b"),
        "sockets_a": lab.multicast_sockets("a"),
        "sockets_b": lab.multicast_sockets("b"),
        "established_a": lab.established_between("a"),
        "established_b": lab.established_between("b"),
    }
    delta_a = lab.tc_delta(before["tc_a"], after["tc_a"])
    delta_b = lab.tc_delta(before["tc_b"], after["tc_b"])
    for side, delta, sockets in (
            ("a", delta_a, after["sockets_a"]),
            ("b", delta_b, after["sockets_b"])):
        for key in ("multicast_tx_pkts", "multicast_rx_pkts",
                    "tcp_syn_pkts", "tcp_pkts", "quic_pkts"):
            if delta[key] != 0:
                raise RuntimeError(
                    f"opt-out {side} saw unexpected traffic {key}={delta[key]}")
        if sockets:
            raise RuntimeError(f"opt-out {side} retained discovery socket: {sockets}")
    if after["status_a"]["peer_count"] != 0 or after["status_b"]["peer_count"] != 0:
        raise RuntimeError(f"opt-out peer counts not idle: {after}")
    record["opt_out_silence"] = {
        "observation_seconds": lab.args.observation_seconds,
        "before": before,
        "after": after,
        "delta_a": delta_a,
        "delta_b": delta_b,
        "mechanisms": {
            "a": "--discover off",
            "b": "WW_DISCOVER=off",
        },
    }
    probe_a = lab.probe("a")
    probe_b = lab.probe("b")
    connected_a = probe_a.command(
        "CONNECT /ip4/127.0.0.1/tcp/43144 /keys/identity-a", "connected")
    connected_b = probe_b.command(
        "CONNECT /ip4/127.0.0.1/tcp/43144 /keys/identity-b", "connected")
    record["probe_a_connected"] = connected_a
    record["probe_b_connected"] = connected_b
    if (not connected_a.get("has_vat_dialer")
            or not connected_b.get("has_vat_dialer")):
        raise RuntimeError("opt-out owner session lacks VatClient")
    cid_a = record["kubo_a"]["content_cid"]
    record["provider_before_contact"] = probe_a.command(
        f"PROVIDE {cid_a}", "provided")
    found = probe_b.command(f"FIND {cid_a} 4", "found")
    if found.get("count") != 0 or find_peer_ids(found):
        raise RuntimeError(f"opt-out unexpectedly found remote provider: {found}")
    after_lookup = {
        "tc_a": lab.tc_counts("a"),
        "tc_b": lab.tc_counts("b"),
        "status_a": lab.status("a"),
        "status_b": lab.status("b"),
        "established_a": lab.established_between("a"),
        "established_b": lab.established_between("b"),
    }
    lookup_delta_a = lab.tc_delta(after["tc_a"], after_lookup["tc_a"])
    lookup_delta_b = lab.tc_delta(after["tc_b"], after_lookup["tc_b"])
    for side, delta in (("a", lookup_delta_a), ("b", lookup_delta_b)):
        if any(delta.values()):
            raise RuntimeError(
                f"opt-out probe lookup produced traffic on {side}: {delta}")
    if (after_lookup["status_a"]["peer_count"] != 1
            or after_lookup["status_b"]["peer_count"] != 1):
        raise RuntimeError(f"opt-out Host contact after local probes: {after_lookup}")
    if after_lookup["established_a"] or after_lookup["established_b"]:
        raise RuntimeError(f"opt-out established host connection: {after_lookup}")
    record["provider_lookup_while_opted_out"] = found
    record["provider_lookup_traffic_delta"] = {
        "a": lookup_delta_a,
        "b": lookup_delta_b,
    }
    record["after_opt_out_probes"] = after_lookup
    lab.check_kubo_mdns_control()
    lab.check_host_isolation("after")
    probe_a.stop()
    probe_b.stop()
    record["probe_errors"] = {"a": probe_a.errors, "b": probe_b.errors}
    record["checks"] = {
        "host_isolation": "passed",
        "opt_out_cli_and_env_silence": "passed",
        "opt_out_no_host_contact": "passed",
        "opt_out_no_provider_contact": "passed",
        "kubo_mdns_off_control": "passed",
    }
    record["status"] = "passed"
    return record


def environment(args):
    docker_version = docker("version", "--format", "{{json .Server}}").stdout.strip()
    server = json.loads(docker_version)
    def image_id(name):
        return json.loads(docker(
            "image", "inspect", name).stdout)[0]["Id"]
    return {
        "scope": "virtual LAN / OrbStack container evidence; not physical #1050 acceptance",
        "date": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "host_platform": run(["uname", "-srm"]).stdout.strip(),
        "orb_version": run(["orb", "version"]).stdout.strip(),
        "docker_server_version": server.get("Version"),
        "runtime_image": {
            "name": args.image,
            "id": image_id(args.image),
        },
        "kubo_image": {
            "name": args.kubo_image,
            "id": image_id(args.kubo_image),
            "binary_version": "0.33.0",
        },
        "linux_ww": {
            "path": str(args.ww.resolve()),
            "sha256": sha256_file(args.ww),
        },
        "linux_probe": {
            "path": str(args.probe.resolve()),
            "sha256": sha256_file(args.probe),
        },
        "stock_fhs": str(args.fhs.resolve()),
        "physical_acceptance": "untested; tracked separately under #1050",
        "blocked_cases": [],
        "untested_cases": [
            "physical two-machine disconnected-LAN acceptance (#1050)",
            "online Kubo networking variant (qualification uses ipfs daemon --offline plus mDNS disabled)",
            "Kubo content retrieval over the discovered link (local pin/cat only)",
        ],
    }


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("ww", type=Path, help="Linux stock ww executable")
    parser.add_argument("fhs", type=Path, help="staged stock FHS directory")
    parser.add_argument("probe", type=Path, help="Linux stock_lan_probe test binary")
    parser.add_argument("--image", default=DEFAULT_RUNTIME_IMAGE)
    parser.add_argument("--kubo-image", default=DEFAULT_KUBO_IMAGE)
    parser.add_argument("--scenario", choices=SCENARIOS + ("all",), default="all")
    parser.add_argument("--observation-seconds", type=float, default=5.0)
    parser.add_argument("--output", type=Path)
    args = parser.parse_args(argv)
    for path in (args.ww, args.fhs, args.probe):
        if not path.exists():
            parser.error(f"missing required path {path}")
    args.ww = args.ww.resolve(strict=True)
    args.fhs = args.fhs.resolve(strict=True)
    args.probe = args.probe.resolve(strict=True)
    (ROOT / ".context/tmp").mkdir(parents=True, exist_ok=True)
    if docker("context", "show").stdout.strip() != "orbstack":
        parser.error("select OrbStack with DOCKER_CONTEXT=orbstack")
    docker("info")
    selected = SCENARIOS if args.scenario == "all" else (args.scenario,)
    report = {
        "environment": environment(args),
        "scenarios": [],
        "summary": {
            "passed": [],
            "blocked": [],
            "untested": [
                "physical two-machine disconnected-LAN acceptance (#1050)",
                "online Kubo networking variant (qualification uses ipfs daemon --offline plus mDNS disabled)",
                "Kubo content retrieval over the discovered link (local pin/cat only)",
            ],
        },
    }
    for scenario in selected:
        print(f"=== scenario {scenario} ===", flush=True)
        started = time.monotonic()
        if scenario == "probe":
            result = run_network_probe(args)
        elif scenario == "dual":
            result = run_transport_scenario(
                args, "dual",
                f"/ip4/0.0.0.0/tcp/{TCP_PORT},/ip4/0.0.0.0/udp/{QUIC_PORT}/quic-v1",
                f"/ip4/127.0.0.1/tcp/{TCP_PORT}")
        elif scenario == "tcp":
            result = run_transport_scenario(
                args, "tcp",
                f"/ip4/0.0.0.0/tcp/{TCP_PORT}",
                f"/ip4/127.0.0.1/tcp/{TCP_PORT}")
        elif scenario == "quic":
            result = run_transport_scenario(
                args, "quic",
                f"/ip4/0.0.0.0/udp/{QUIC_PORT}/quic-v1",
                f"/ip4/127.0.0.1/udp/{QUIC_PORT}/quic-v1")
        elif scenario == "opt_out":
            result = run_transport_scenario(
                args, "opt_out",
                f"/ip4/0.0.0.0/tcp/{TCP_PORT},/ip4/0.0.0.0/udp/{QUIC_PORT}/quic-v1",
                f"/ip4/127.0.0.1/tcp/{TCP_PORT}")
        else:
            raise AssertionError(scenario)
        result["elapsed_seconds"] = round(time.monotonic() - started, 1)
        report["scenarios"].append(result)
        if result.get("status") == "passed":
            report["summary"]["passed"].append(scenario)
        else:
            report["summary"]["blocked"].append(scenario)
        print(
            f"SCENARIO {scenario} {result.get('status')} "
            f"elapsed={result['elapsed_seconds']}s "
            f"checks={sorted(result.get('checks', {}).items())}",
            flush=True,
        )
    if args.output:
        args.output.write_text(json.dumps(report, indent=2, sort_keys=True) + "\n")
    if (report["summary"]["blocked"]
            or len(report["summary"]["passed"]) != len(selected)):
        raise RuntimeError(f"qualification incomplete: {report['summary']}")
    print("PASS virtual LAN stock-Host qualification", flush=True)
    print(json.dumps(report["summary"], sort_keys=True), flush=True)


if __name__ == "__main__":
    main()

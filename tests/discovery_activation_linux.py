#!/usr/bin/env python3
"""Qualify stock discovery activation packet counters in a disposable Linux namespace.

This is container/veth evidence, not physical disconnected-LAN acceptance.
It runs the real Linux `ww` Host with a staged stock FHS served from a local
immutable block fixture, then observes UDP/8822 packet counters on a veth pair
for default activation, explicit CLI/environment opt-out, whiteout masking and
whiteout withdrawal.
"""

import argparse
import base64
import json
import os
from pathlib import Path
import re
import socket
import subprocess
import sys
import tempfile
import threading
import time
import urllib.parse
import urllib.request
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

SCENARIOS = (
    "default",
    "cli_off",
    "env_off",
    "whiteout_masked",
    "whiteout_withdrawn",
)
OBSERVATION_SECONDS = 5.0
GROUP_PORT = 8822
DEFAULT_IMAGE = "ww-linux-builder:local"


def run(command, **kwargs):
    return subprocess.check_output(command, **kwargs)


def read_varint(data, i=0):
    value = shift = 0
    while True:
        byte = data[i]
        i += 1
        value |= (byte & 0x7F) << shift
        if byte < 0x80:
            return value, i
        shift += 7


def cbor_item(data, i=0):
    initial = data[i]
    i += 1
    major, add = initial >> 5, initial & 0x1F
    if add < 24:
        arg = add
    elif add == 24:
        arg = data[i]
        i += 1
    elif add == 25:
        arg = int.from_bytes(data[i : i + 2], "big")
        i += 2
    elif add == 26:
        arg = int.from_bytes(data[i : i + 4], "big")
        i += 4
    elif add == 27:
        arg = int.from_bytes(data[i : i + 8], "big")
        i += 8
    else:
        raise ValueError(f"unsupported CBOR additional info {add}")
    if major == 0:
        return arg, i
    if major == 1:
        return -1 - arg, i
    if major == 2:
        return data[i : i + arg], i + arg
    if major == 3:
        return data[i : i + arg].decode(), i + arg
    if major == 4:
        out = []
        for _ in range(arg):
            item, i = cbor_item(data, i)
            out.append(item)
        return out, i
    if major == 5:
        out = {}
        for _ in range(arg):
            key, i = cbor_item(data, i)
            value, i = cbor_item(data, i)
            out[key] = value
        return out, i
    if major == 6:
        item, i = cbor_item(data, i)
        return (arg, item), i
    if major == 7:
        return None, i
    raise ValueError(f"unsupported CBOR major type {major}")


def cid_string(raw):
    return "b" + base64.b32encode(raw).decode().rstrip("=").lower()


def parse_cid_bytes(block, i=0):
    start = i
    _, i = read_varint(block, i)  # version
    _, i = read_varint(block, i)  # codec
    _, i = read_varint(block, i)  # multihash code
    length, i = read_varint(block, i)
    i += length
    return cid_string(block[start:i]), i


def car_contents(body):
    header_len, i = read_varint(body, 0)
    header = body[i : i + header_len]
    i += header_len
    obj, _ = cbor_item(header, 0)
    root = cid_string(obj["roots"][0][1][1:])
    blocks = {}
    while i < len(body):
        section_len, i = read_varint(body, i)
        section = body[i : i + section_len]
        i += section_len
        cid, offset = parse_cid_bytes(section, 0)
        blocks[cid] = section[offset:]
    return root, blocks


class MockKubo:
    """Serve pre-exported immutable blocks and immutable stat results."""

    def __init__(self, input_dir):
        self.meta = json.loads((input_dir / "meta.json").read_text())
        self.blocks = {
            path.name: path.read_bytes() for path in (input_dir / "blocks").iterdir()
        }
        self.root = self.meta["root"]
        self.requests = []

        meta = self.meta
        blocks = self.blocks
        requests = self.requests

        class Handler(BaseHTTPRequestHandler):
            def log_message(self, *args):
                pass

            def reply(self, status, body, content_type="application/octet-stream"):
                if isinstance(body, str):
                    body = body.encode()
                self.send_response(status)
                self.send_header("Content-Type", content_type)
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            def stat_for(self, arg):
                if arg == f"/ipfs/{meta['root']}":
                    return meta["root_stat"]
                if arg.startswith("/ipfs/"):
                    rest = arg[len("/ipfs/") :]
                    if "/" in rest:
                        return meta["paths"].get(rest.split("/", 1)[1])
                    return meta["cid_stats"].get(rest)
                return None

            def do_POST(self):
                parsed = urllib.parse.urlparse(self.path)
                query = urllib.parse.parse_qs(parsed.query)
                path = parsed.path
                length = int(self.headers.get("Content-Length", "0"))
                body = self.rfile.read(length) if length else b""
                requests.append(path)
                try:
                    if path == "/api/v0/id":
                        return self.reply(
                            200,
                            json.dumps(
                                {
                                    "ID": "12D3KooWPvhLvebDbQgetrmadped9WwkkSBu7fmtKNqVXgqhVr19",
                                    "Addresses": [],
                                }
                            ),
                            "application/json",
                        )
                    if path == "/api/v0/block/get":
                        cid = query.get("arg", [""])[0]
                        if cid in blocks:
                            return self.reply(200, blocks[cid])
                        return self.reply(
                            500,
                            json.dumps(
                                {"Message": "block not found", "Code": 0, "Type": "error"}
                            ),
                            "application/json",
                        )
                    if path in ("/api/v0/pin/add", "/api/v0/pin/rm"):
                        return self.reply(
                            200,
                            json.dumps({"Pins": query.get("arg", [])}),
                            "application/json",
                        )
                    if path == "/api/v0/pin/ls":
                        return self.reply(
                            200,
                            json.dumps(
                                {"Keys": {cid: {"Type": "recursive"} for cid in blocks}}
                            ),
                            "application/json",
                        )
                    if path == "/api/v0/dag/import":
                        start = body.find(b"\r\n\r\n") + 4
                        end = body.rfind(b"\r\n--")
                        root_cid, imported = car_contents(body[start:end])
                        blocks.update(imported)
                        response = (
                            json.dumps(
                                {
                                    "Root": {
                                        "Cid": {"/": root_cid},
                                        "PinErrorMsg": "",
                                    }
                                }
                            )
                            + "\n"
                        )
                        return self.reply(200, response, "application/json")
                    if path == "/api/v0/files/stat":
                        obj = self.stat_for(query.get("arg", [""])[0])
                        if obj is None:
                            return self.reply(
                                500,
                                json.dumps(
                                    {"Message": "not found", "Code": 0, "Type": "error"}
                                ),
                                "application/json",
                            )
                        return self.reply(200, json.dumps(obj), "application/json")
                    if path == "/api/v0/swarm/peers":
                        return self.reply(
                            200, json.dumps({"Peers": []}), "application/json"
                        )
                    return self.reply(404, f"unsupported mock endpoint {path}")
                except Exception as error:  # pragma: no cover - fixture diagnostics
                    return self.reply(500, str(error))

        class Server(ThreadingHTTPServer):
            daemon_threads = True

        self.server = Server(("127.0.0.1", 0), Handler)
        self.url = f"http://127.0.0.1:{self.server.server_address[1]}"
        self.thread = threading.Thread(
            target=self.server.serve_forever, daemon=True
        )

    def __enter__(self):
        self.thread.start()
        return self

    def __exit__(self, *exc):
        self.server.shutdown()
        self.thread.join(timeout=5)
        self.server.server_close()


def tc_counts(dev, direction):
    output = run(
        ["tc", "-s", "filter", "show", "dev", dev, direction],
        text=True,
    )
    current = None
    for line in output.splitlines():
        match = re.search(r"filter .*pref (\d+)", line)
        if match:
            current = int(match.group(1))
        match = re.search(r"Sent (\d+) bytes (\d+) pkt", line)
        if match and current == 1:
            return int(match.group(1)), int(match.group(2))
    raise RuntimeError(
        f"missing pref-1 tc counter for {dev} {direction}:\n{output}"
    )


def setup_network():
    for argv in (
        ["ip", "link", "set", "lo", "up"],
        ["ip", "link", "add", "eth0", "type", "veth", "peer", "name", "peer0"],
        ["ip", "link", "set", "peer0", "up"],
        ["ip", "link", "set", "eth0", "up"],
        ["ip", "addr", "add", "10.42.0.1/24", "dev", "eth0"],
        ["tc", "qdisc", "add", "dev", "eth0", "clsact"],
        ["tc", "qdisc", "add", "dev", "peer0", "clsact"],
        [
            "tc", "filter", "add", "dev", "eth0", "egress", "protocol", "ip",
            "pref", "1", "flower", "ip_proto", "udp", "dst_port", str(GROUP_PORT),
            "action", "pass",
        ],
        [
            "tc", "filter", "add", "dev", "peer0", "ingress", "protocol", "ip",
            "pref", "1", "flower", "ip_proto", "udp", "dst_port", str(GROUP_PORT),
            "action", "pass",
        ],
    ):
        subprocess.run(
            argv, check=True, stdout=subprocess.DEVNULL, stderr=subprocess.STDOUT
        )


def free_port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def worker_main(argv):
    parser = argparse.ArgumentParser()
    parser.add_argument("--binary", required=True)
    parser.add_argument("--input", required=True)
    parser.add_argument("--scenario", required=True, choices=SCENARIOS)
    args = parser.parse_args(argv)

    setup_network()
    input_dir = Path(args.input)
    with MockKubo(input_dir) as mock:
        root = mock.meta["root"]
        whiteout = mock.meta["whiteout"]
        home = Path(tempfile.mkdtemp(prefix="ww-stock-activation-"))
        os.chmod(home, 0o700)
        admin = free_port()
        command = [
            args.binary,
            "boot",
            "--insecure-ephemeral",
            "--root-cid",
            root,
            "--ipfs-url",
            mock.url,
            "--listen",
            "/ip4/127.0.0.1/tcp/0",
            "--with-http-admin",
            f"127.0.0.1:{admin}",
            "--executor-threads",
            "1",
        ]
        if args.scenario == "whiteout_masked":
            command.append(f"/ipfs/{whiteout}")
        if args.scenario == "cli_off":
            command.extend(["--discover", "off"])
        env = {
            key: value
            for key, value in os.environ.items()
            if not key.startswith(("WW_", "IPFS_"))
        }
        env.update(
            HOME=str(home),
            TMPDIR=str(home),
            WW_CWASM_DIR=str(home / "cwasm"),
            WW_LOG_FORMAT="compact",
            RUST_LOG="info",
            NO_COLOR="1",
        )
        if args.scenario == "env_off":
            env["WW_DISCOVER"] = "off"
        log_path = home / "host.log"
        started = time.monotonic()
        with log_path.open("wb") as log:
            process = subprocess.Popen(
                command,
                env=env,
                stdin=subprocess.DEVNULL,
                stdout=log,
                stderr=subprocess.STDOUT,
            )
        try:
            deadline = time.monotonic() + 60
            ready_ms = None
            while time.monotonic() < deadline:
                if process.poll() is not None:
                    raise RuntimeError(
                        f"ww exited {process.returncode} before readiness\n"
                        + log_path.read_text(errors="replace")[-4000:]
                    )
                try:
                    with urllib.request.urlopen(
                        f"http://127.0.0.1:{admin}/readyz", timeout=1
                    ) as response:
                        if response.status == 200:
                            ready_ms = round((time.monotonic() - started) * 1000, 1)
                            break
                except Exception:
                    time.sleep(0.05)
            if ready_ms is None:
                raise RuntimeError(
                    "ww did not become ready\n"
                    + log_path.read_text(errors="replace")[-4000:]
                )
            tx_before_bytes, tx_before_pkts = tc_counts("eth0", "egress")
            rx_before_bytes, rx_before_pkts = tc_counts("peer0", "ingress")
            time.sleep(OBSERVATION_SECONDS)
            with urllib.request.urlopen(
                f"http://127.0.0.1:{admin}/version", timeout=5
            ) as response:
                version = json.loads(response.read())
            tx_total_bytes, tx_total_pkts = tc_counts("eth0", "egress")
            rx_total_bytes, rx_total_pkts = tc_counts("peer0", "ingress")
            tx_bytes = tx_total_bytes - tx_before_bytes
            tx_pkts = tx_total_pkts - tx_before_pkts
            rx_bytes = rx_total_bytes - rx_before_bytes
            rx_pkts = rx_total_pkts - rx_before_pkts
            sockets = run(["ss", "-Huan"], text=True).splitlines()
            discovery_sockets = [
                line.strip()
                for line in sockets
                if f":{GROUP_PORT}" in line
            ]
            result = {
                "scenario": args.scenario,
                "ready_ms": ready_ms,
                "observation_seconds": OBSERVATION_SECONDS,
                "counter_scope": "post-ready delta; filters installed before boot",
                "multicast_tx_bytes": tx_bytes,
                "multicast_tx_pkts": tx_pkts,
                "peer_multicast_rx_bytes": rx_bytes,
                "peer_multicast_rx_pkts": rx_pkts,
                "effective_root": version.get("kernel_effective_root"),
                "udp_8822_sockets": discovery_sockets,
            }
            print("RESULT " + json.dumps(result, sort_keys=True), flush=True)
        finally:
            process.terminate()
            try:
                process.wait(timeout=10)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait()
            log_path.chmod(0o644)


def ipfs_cli(kubo_env, *args):
    parsed = urllib.parse.urlparse(kubo_env["IPFS_API"])
    api = f"/ip4/{parsed.hostname}/tcp/{parsed.port}"
    return run(
        ["ipfs", "--api", api, *args],
        env=dict(os.environ, **kubo_env),
    )


def prepare_inputs(host_ww, fhs, input_dir):
    sys.path.insert(0, str(Path(__file__).resolve().parent))
    from kubo_fixture import isolated_kubo

    blocks_dir = input_dir / "blocks"
    blocks_dir.mkdir()
    with isolated_kubo() as kubo:
        api = kubo["IPFS_API"]
        root = (
            ipfs_cli(
                kubo,
                "add",
                "-Qr",
                "--cid-version=1",
                "--raw-leaves=true",
                "--hash=sha2-256",
                "--chunker=size-262144",
                str(fhs),
            )
            .decode()
            .strip()
        )
        env = {
            key: value
            for key, value in os.environ.items()
            if not key.startswith(("WW_", "IPFS_"))
        }
        env["HOME"] = str(input_dir / "host-home")
        (input_dir / "host-home").mkdir()
        whiteout = run(
            [
                str(host_ww),
                "image",
                "whiteout",
                "--ipfs-url",
                api,
                "/boot/discovery.wasm",
            ],
            env=env,
            text=True,
        ).strip()
        blocks = {}

        def fetch(cid):
            if cid in blocks:
                return
            data = ipfs_cli(kubo, "block", "get", cid)
            blocks[cid] = data
            try:
                dag = json.loads(ipfs_cli(kubo, "dag", "get", cid))
            except subprocess.CalledProcessError:
                return
            if isinstance(dag, dict):
                for link in dag.get("Links", []):
                    value = link.get("Hash", {})
                    if isinstance(value, dict) and "/" in value:
                        fetch(value["/"])

        fetch(root)
        fetch(whiteout)

        def stat_path(path):
            request = urllib.request.Request(
                f"{api}/api/v0/files/stat?arg={urllib.parse.quote(path, safe='')}",
                method="POST",
            )
            with urllib.request.urlopen(request, timeout=10) as response:
                return json.loads(response.read())

        root_stat = stat_path(f"/ipfs/{root}")
        paths = {}
        for path in sorted(fhs.rglob("*")):
            relative = path.relative_to(fhs).as_posix()
            paths[relative] = stat_path(f"/ipfs/{root}/{relative}")
        cid_stats = {
            cid: {"Hash": cid, "Size": len(data), "Type": "file"}
            for cid, data in blocks.items()
        }
    for cid, data in blocks.items():
        (blocks_dir / cid).write_bytes(data)
        (blocks_dir / cid).chmod(0o644)
    meta = {
        "root": root,
        "whiteout": whiteout,
        "root_stat": root_stat,
        "paths": paths,
        "cid_stats": cid_stats,
    }
    (input_dir / "meta.json").write_text(json.dumps(meta, indent=2))
    (input_dir / "meta.json").chmod(0o644)
    blocks_dir.chmod(0o755)
    input_dir.chmod(0o755)
    return meta


def host_main(argv):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path, help="Linux ww executable")
    parser.add_argument("fhs", type=Path, help="staged stock FHS directory")
    parser.add_argument(
        "--host-ww",
        type=Path,
        default=Path("target/debug/ww"),
        help="host ww binary used to author the whiteout descriptor",
    )
    parser.add_argument("--image", default=DEFAULT_IMAGE)
    parser.add_argument("--output", type=Path)
    args = parser.parse_args(argv)
    script = Path(__file__).resolve()
    binary = args.binary.resolve(strict=True)
    fhs = args.fhs.resolve(strict=True)
    host_ww = args.host_ww.resolve(strict=True)
    input_dir = Path(tempfile.mkdtemp(prefix="ww-discovery-activation-"))
    try:
        meta = prepare_inputs(host_ww, fhs, input_dir)
        print(
            f"FIXTURE root={meta['root']} whiteout={meta['whiteout']} "
            f"blocks={len(list((input_dir / 'blocks').iterdir()))} "
            f"observation_seconds={OBSERVATION_SECONDS}"
        )
        records = []
        for scenario in SCENARIOS:
            name = f"ww-discovery-activation-{os.getpid()}-{scenario}"
            command = [
                "docker", "run", "--rm", "--pull=never", "--name", name,
                "--network=none", "--cap-drop=ALL", "--cap-add=NET_ADMIN",
                "-v", f"{script}:/worker.py:ro",
                "-v", f"{binary}:/ww:ro",
                "-v", f"{input_dir}:/input:ro",
                "--entrypoint", "/usr/bin/python3",
                args.image, "/worker.py", "--worker",
                "--binary", "/ww", "--input", "/input", "--scenario", scenario,
            ]
            try:
                result = subprocess.run(
                    command, capture_output=True, text=True, timeout=120
                )
            except subprocess.TimeoutExpired:
                subprocess.run(
                    ["docker", "rm", "-f", name],
                    stdout=subprocess.DEVNULL,
                    stderr=subprocess.DEVNULL,
                )
                raise
            finally:
                subprocess.run(
                    ["docker", "rm", "-f", name],
                    stdout=subprocess.DEVNULL,
                    stderr=subprocess.DEVNULL,
                )
            if result.returncode != 0:
                raise RuntimeError(
                    f"{scenario} container failed ({result.returncode})\n"
                    + result.stdout
                    + result.stderr
                )
            payload = None
            for line in result.stdout.splitlines():
                if line.startswith("RESULT "):
                    payload = json.loads(line[len("RESULT ") :])
            if payload is None:
                raise RuntimeError(
                    f"{scenario} returned no RESULT\n{result.stdout}{result.stderr}"
                )
            records.append(payload)
            print(
                "SCENARIO "
                + " ".join(f"{key}={payload[key]}" for key in (
                    "scenario", "ready_ms", "observation_seconds",
                    "multicast_tx_bytes", "multicast_tx_pkts",
                    "peer_multicast_rx_bytes", "peer_multicast_rx_pkts",
                    "effective_root",
                ))
            )
        by_name = {record["scenario"]: record for record in records}
        for scenario, record in by_name.items():
            if scenario in ("default", "whiteout_withdrawn"):
                if record["multicast_tx_pkts"] <= 0 or record["peer_multicast_rx_pkts"] <= 0:
                    raise RuntimeError(
                        f"{scenario} did not observe multicast packets: {record}"
                    )
            else:
                if record["multicast_tx_pkts"] != 0 or record["peer_multicast_rx_pkts"] != 0:
                    raise RuntimeError(
                        f"{scenario} did not observe packet silence: {record}"
                    )
            if scenario == "whiteout_masked":
                if record["effective_root"] == meta["root"]:
                    raise RuntimeError(
                        f"whiteout did not change effective root: {record}"
                    )
            elif record["effective_root"] != meta["root"]:
                raise RuntimeError(f"unexpected effective root: {record}")
        summary = {
            "base_root": meta["root"],
            "whiteout": meta["whiteout"],
            "observation_seconds": OBSERVATION_SECONDS,
            "scenarios": records,
        }
        if args.output:
            args.output.write_text(json.dumps(summary, indent=2) + "\n")
        print(
            "PASS: observed multicast packet counters for default activation, "
            "explicit CLI/environment opt-out, whiteout masking and withdrawal"
        )
    finally:
        for path in sorted(input_dir.rglob("*"), reverse=True):
            try:
                path.chmod(0o700)
            except OSError:
                pass
        import shutil

        shutil.rmtree(input_dir, ignore_errors=True)


if __name__ == "__main__":
    if "--worker" in sys.argv:
        worker_main(sys.argv[sys.argv.index("--worker") + 1 :])
    else:
        host_main(sys.argv[1:])

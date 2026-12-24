"""Drive the real RTNETLINK observer in a private Linux namespace."""
import argparse
import signal
import subprocess as sp
from pathlib import Path

TEST = "host::interfaces::watch::linux::tests::namespace"


def main(binary, image, topic_wasm=None):
    test = TEST
    extra = []
    if topic_wasm:
        test = "datagram::tests::interfaces::observed::namespace"
        extra = ["-v", f"{topic_wasm.resolve(strict=True)}:/topic.wasm:ro",
                 "-e", "TOPIC_WASM=/topic.wasm", "--tmpfs", "/tmp:mode=1777"]
    node = sp.check_output([
        "docker", "run", "--pull=never", "-d", "--network=none",
        "--cap-drop=ALL", "--cap-add=NET_ADMIN", "--read-only",
        "-v", f"{binary.resolve(strict=True)}:/probe:ro",
        *extra, image, "sleep", "120",
    ], text=True, timeout=15).strip()

    def ip(batch):
        sp.run(["docker", "exec", "-i", node, "ip", "-batch", "-"],
               input=batch + "\n", text=True, timeout=10, check=True)

    def add(index, octet):
        return (f"link add probe{index} index {index} type dummy\n"
                f"link set probe{index} multicast on up\n"
                f"addr add 192.0.2.{octet}/24 dev probe{index} noprefixroute")

    change = "addr replace 192.0.2.1/24 dev probe41 noprefixroute"
    steps = {
        "startup": add(41, 1) + "\n" + add(42, 2),
        "overflow": "\n".join([change] * 128),
        "identical": change,
        "replace": ("addr del 192.0.2.1/24 dev probe41\n"
                    "addr add 192.0.2.3/24 dev probe41 noprefixroute"),
        "reuse": "link del probe41\n" + add(41, 3),
        "duplicate": add(43, 3) + "\n" + add(44, 4),
        "restore": "link del probe43",
    }

    if topic_wasm:
        steps = {
            "startup": add(41, 1),
            "replace": steps["replace"],
            "remove": "link del probe41",
            "restore": add(41, 3),
        }

    def timeout(*_):
        raise TimeoutError("interface observer stalled")

    proc = None
    try:
        signal.signal(signal.SIGALRM, timeout)
        signal.alarm(90)
        ip("link set lo up")
        proc = sp.Popen([
            "docker", "exec", "-i", "--user=65534:65534", node,
            "/probe", "--exact", test, "--ignored", "--nocapture",
        ], text=True, stdin=sp.PIPE, stdout=sp.PIPE)
        for line in proc.stdout:
            print(line.rstrip(), flush=True)
            if line.startswith("STEP "):
                step = line.split()[1]
                ip(steps.pop(step))
                print(step, file=proc.stdin, flush=True)
        if proc.wait(timeout=10) or steps:
            raise RuntimeError(f"observer failed, remaining steps {list(steps)}")
    finally:
        signal.alarm(0)
        sp.run(["docker", "rm", "-f", node], check=True, timeout=15, stdout=sp.DEVNULL)
        if proc:
            proc.wait(timeout=10)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("image", help="Local Linux image with iproute2 and dummy links")
    parser.add_argument("--topic-wasm", type=Path, help="Run the P3 fanout binary with this Cell")
    args = parser.parse_args()
    main(args.binary, args.image, args.topic_wasm)

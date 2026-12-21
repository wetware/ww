# Checkpoint 2B — Experimental IPv4 multicast through ordinary P3 Cells

The [opt-in adapter](host/datagram/tests/multicast.rs) attaches real UDP
sockets to the [2A fixture](datagram.md). The same ordinary Rust Cell uses
the production Topic bindings, `Membrane.extras` and P3 transport.
The [recording sink](host/datagram.rs) accepts bounded hints only. It never
dials, updates PeerStore or grants authority.

## Socket and queue ownership

One interface generation owns one receiver, one sender and one local I/O
task. Both sockets bind to the interface index. The receiver binds to the
group and port, joins on the local IPv4 address and requests `IP_PKTINFO`.
Linux disables `IP_MULTICAST_ALL`. The Host checks the ingress index,
destination and source before putting bytes and the UDP source socket
address into the bounded Topic. It discards truncated datagrams.

The sender binds to the local unicast IP and an ephemeral UDP port. The
Host fixes the outgoing interface, destination and TTL 1. This split
allows an unrelated unicast socket to use the multicast port. A single
group-bound socket could transmit on Linux. On macOS that send failed
with `EADDRNOTAVAIL`. A separate sender worked on both platforms.

A publication acknowledges admission to the two-message outbox. The task
drains it without waiting for subscribers or retrying failed sends. The
production `InMemoryTopic` gives each subscription two queued frames and
one outstanding callback. The fixture retains the [2A limits](datagram.md#provisional-budgets)
and manual candidate budget clock. The outbox now drains to the network.
The limits exclude kernel buffers, RPC transport and Wasm allocations.

Explicit retirement stops new admissions, signals the socket task, shuts
down the Topic and joins both delivery and socket work. Epoch changes wake
the socket task and Topic workers independently. Closing the sockets
releases membership. The test driver supplies retirement notifications.
It does not measure OS watcher latency or guarantee isolation before the
Host observes a change.

## Reproduce

Run from the repository root with submodules initialized and the
[pinned P3 tools](../../../scripts/build_wasip3_component.sh) configured.
The default fixture command skips the live tests. Fast CI explicitly runs
the loopback test as an unprivileged user. Only the manual Linux overlap
driver needs network administration privileges. The loopback test needs
Linux `lo` or macOS `lo0`. It enables multicast loopback on that interface
and uses the fixture group `239.1.2.3:44000`. Only this probe permits a
loopback datagram from the local IP. Candidate eligibility still excludes self.

```bash
set -euo pipefail
make -f Makefile -f tests/fixtures/topic/probe.mk topic-probe
export TOPIC_WASM="$PWD/target/wasip3/wasm32-wasip3/release/topic_probe.wasm"
manifest=tests/fixtures/topic/host/Cargo.toml
cargo test --locked --manifest-path "$manifest" --test fanout \
  multicast::loopback -- --ignored --nocapture
```

For the [overlap test](host/datagram/tests/multicast/linux.rs), continue
in the same shell on GNU/Linux with Python 3, jq and local Docker Engine.
The binary must match the container architecture and glibc. The kernel
must support veth, explicit interface indices and `SO_BINDTOIFINDEX`.
Image preparation can use the network. The test itself uses only private
namespaces. The [driver](multicast_linux.py) never edits host routes.

```bash
binary=$(
  cargo test --locked --manifest-path "$manifest" --test fanout \
    --no-run --message-format=json |
    jq -er 'select(.reason == "compiler-artifact" and .target.name == "fanout" and .executable) | .executable'
)
image=$(docker build -q - <<'DOCKERFILE'
FROM debian:13-slim
RUN apt-get update && apt-get install -y --no-install-recommends iproute2
DOCKERFILE
)
docker pull python:3.13-slim-trixie
python3 -u tests/fixtures/topic/multicast_linux.py "$binary" "$TOPIC_WASM" "$image"
```

The driver creates disposable `--network=none` containers. Setup uses
`NET_ADMIN` and a private shared PID namespace for veth placement.
Unprivileged Python peers join the endpoint network namespaces. The
unprivileged Rust test receives the binary and component as read-only
mounts. Driver commands and RPC acknowledgements sequence events. The
deadline detects stalls. Success ends with
`PASS isolated P3 multicast and socket cleanup`.

## Observations

See the [qualification traces](multicast-evidence.txt) from checkpoint
`151daa02`. Ephemeral ports, interface indices, event order and binary
hashes can vary between runs. The Linux test
uses the [ratified endpoint](datagram.md#ratified-decisions-for-later-1043-checkpoints)
only inside disconnected veth networks. It supplies the endpoint directly.

1. Both remote peers used `192.0.2.22:49001`. The ordinary route preferred
   B. Two Cells on A and one on B published bytes. Independent Python
   receivers matched each sender's IP and port, payload, group, destination
   port and incoming TTL. The Cells reported the observed UDP source.
   Separate sinks recorded the same proposed TCP address on distinct links.
2. Independent listeners received traffic for another group, another
   port and same-port unicast. The Host rejected a 97-byte datagram.
   Revoking A's sink left delivery operational. A blocked subscriber saw
   sequences 1, 3 and 4 while its sibling progressed through 5. The Host
   cancelled the blocked subscription twice without another callback.
3. The driver retired A, replaced its address on the same index and
   verified traffic from the replacement. The Cell observed a changed
   peer source port of 49002. The driver removed A during a callback and
   moved its address to B. B received only its own expected publication.
   A fresh veth reused A's name, address and index. Retained grants failed
   before and after reuse. Fresh grants delivered and recorded a hint.
4. The driver advanced the epoch with two blocked callbacks and two
   additional admitted frames. Neither queued frame reached a Cell.
   Both discovery memberships disappeared and `ss` found no UDP sockets
   in the hub namespace.

## Outstanding qualification

Linux veth links exercise real kernel routing and multicast in isolated
namespaces. macOS evidence covers loopback only. Repeat the overlapping
link, address replacement and retirement tests on a Mac with two controlled
links. Record whether the kernel actually reuses the interface index.
Neither platform establishes physical disconnected-LAN discovery.

The fixture injects retirement events. Production still needs interface
change detection and qualification of the interval before notification.
Configuration parsing, stock activation, Survey, authentication and
PeerStore admission remain outside this experiment.

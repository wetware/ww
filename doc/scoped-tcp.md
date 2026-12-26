# Qualifying interface-scoped IPv4 TCP

`Net::dial_scoped_tcp` starts one Host-selected TCP attempt. Automatic LAN
discovery remains inactive. The Host supplies the expected PeerID, destination,
interface index, local address and generation token. An authenticated
connection grants no application authority.

## Lifetime and isolation

- Use a fresh `CancellationToken` for each interface generation. Cancel the
  previous token when the link or address changes, even if the OS reuses
  the name, address and index. Use a child token to cancel just one attempt.
  The caller owns retirement. The adapter does not monitor interface events.
- The pinned Swarm constructs the transport future inside `Swarm::dial`.
  Only the exclusive caller can install the per-Swarm binding. The TCP hook
  consumes the binding synchronously and checks the full address, role and
  port policy. Recheck this assumption before upgrading libp2p.
- Cancellation drops the TCP, Noise or Yamux future. Admission checks
  retirement again before the stream handler takes queued requests.
  Connection limits run first for the same reason. Keep polling the Swarm
  after denial so the pool can close the rejected muxer.
- The provisional budget counts four pending scoped attempts per Host
  within the existing limit of 16 outbound attempts; scoped stock QUIC
  discovery attempts share this budget and admission map (see
  [discovery transport](discovery-transport.md)). Cancelled IDs still
  count until the Swarm reports an outcome. Retirement leaves admitted
  connections intact.
- A peer with only a pending scoped dial can accept one independent
  ordinary dial. An ordinary dial needs its own route. Further ordinary
  requests retain duplicate suppression. Outbound results match explicit
  requests by `ConnectionId`. An authenticated inbound connection can
  still satisfy a pending `Connect` for the same peer.

## Loopback regressions

Run from the repository root on Linux or macOS with the Host build
prerequisites. Fast CI runs the first command. Full CI runs both suites.

```sh
cargo test --locked -p ww --lib host::scoped_tcp:: -- --test-threads=2
cargo test --locked -p ww --test stream_dial_selection
```

The tests hold a real Noise response, check the ordinary stream's bytes
after scoped rejection and observe socket closure after late admission
denial. They also exercise ordinary QUIC with the scoped budget full,
relay reservation and a direct connection whose ID matches the DCUtR
upgrade. Loopback does not exercise external NAT.

## Linux overlapping links

The [driver](../tests/scoped_tcp_linux.py) runs the ignored
[Linux test](../src/host/scoped_tcp/tests/overlap.rs) from the same
`ww` library test binary. Use a Linux machine with a local Docker Engine,
Bash, Python 3, jq and the repository's Rust and Cap'n Proto build
prerequisites. Use a GNU/Linux binary compatible with the container's
architecture and glibc. The kernel must support veth, network namespaces,
explicit interface indices, `SO_BINDTOIFINDEX`, and `tc` flower filters
with `clsact` and pass/drop actions.

From a checkout with submodules initialized, run the following in Bash.

```bash
set -euo pipefail
binary=$(
  cargo test --locked -p ww --lib --no-run --message-format=json |
    jq -er 'select(.reason == "compiler-artifact" and .target.name == "ww" and .profile.test and .executable) | .executable'
)
image=$(docker build -q - <<'DOCKERFILE'
FROM debian:13-slim
RUN apt-get update && apt-get install -y --no-install-recommends iproute2
DOCKERFILE
)
python3 -u tests/scoped_tcp_linux.py "$binary" "$image"
```

The build can use the network. The driver starts disposable containers
with `--network=none` and gives their setup commands `NET_ADMIN`. The
endpoints share the hub's private PID namespace for veth placement.
The driver runs the Rust binary as UID 65534 and mounts it read-only.
It removes the containers on exit. The test requires no physical link,
Host route edits, Kubo, or running Wetware deployment.

The driver fails on an unexpected outcome or timeout. A passing run ends
with `PASS scoped TCP retirement, independent B and interface index reuse`.
Check these observations in the output.

1. Peers A and B both listen at `10.77.0.9:43144`. Ordinary routing
   prefers B. Each scoped connection authenticates the intended peer.
   Replacing A's address retires the first generation on the same index.
2. A second Host holds a connect in `SYN_SENT` on port 43145. The first
   Host has two held Noise replies on port 43146 and an ordinary connection
   to B. The driver checks the socket interfaces before deleting A.
3. The driver moves A's source address to B and signals retirement.
   A's pending connect and authentication end. Only B's held Noise socket
   remains. B authenticates and the ordinary B connection survives closing
   the scoped connection.
4. B's three SYN counters stay unchanged through retirement. Its fourth
   counter records zero other TCP packets from the moved address.
   A source-only control then reaches B and increases both the service
   SYN count and the fourth counter.
5. C reuses A's name, address and index. Its counters stay at zero for
   the stale token. A fresh generation authenticates C.

The driver controls when the Host observes retirement. The test does
not measure watcher latency or exclude traffic before notification.

## Outstanding macOS qualification

Loopback and interface binding checks do not establish isolation on two
active macOS links. Use a disposable Mac or VM with two independently
controlled IPv4 segments. Place distinct peers at the same address and
ports. Capture TCP traffic on each segment. Repeat address replacement,
link removal during connect and Noise, source migration, and the
source-only control. Verify that only the surviving handshake finishes.
Recreate the removed interface and repeat the stale-token test. Record
index reuse separately if macOS assigns a different index.

# Qualifying interface-scoped IPv4 QUIC v1

`Net::dial_scoped_quic` starts one Host-selected QUIC v1 attempt. Automatic
LAN discovery remains inactive. The Host supplies the expected PeerID,
destination, interface index, local address and generation token. An
authenticated connection grants no application authority.

## Lifetime and isolation

- Use a fresh `CancellationToken` for each interface generation. Cancel the
  previous token when the link or address changes, even if the OS reuses
  the name, address and index. Use a child token to cancel one attempt. The
  caller owns retirement. The adapter does not monitor interface events.
- `Dispatch` carries one scoped intent into the synchronous `Transport::dial`
  call. The pinned Swarm passes the address with `/p2p/<peer>` appended and
  validates the authenticated PeerID. The adapter consumes the intent only
  when the address, dialer role and `PortUse::New` match. It rejects any other
  scoped route. `Reset` clears the slot if `Swarm::dial` returns early.
- Each attempt allocates a fresh IPv4 UDP socket, applies
  `bind_device_by_index_v4` (`IP_BOUND_IF` on macOS, `SO_BINDTOIFINDEX` on
  Linux), binds the selected source address and an ephemeral port, and checks
  the interface index and cancellation token. `if_indextoname` also rejects a
  nonexistent index before Linux send time. After handshake, the attempt
  checks the local address and interface index again.
- Cancellation covers address validation, socket configuration, QUIC
  handshake and TLS authentication. The token also covers the Swarm admission
  check. Retirement after admission leaves the established connection intact.
- The provisional budget counts scoped TCP and QUIC attempts together: at most
  four within the Host's existing limit of 16 outbound attempts. The Host
  tracks both transports by `ConnectionId` in one map and excludes scoped
  results from ordinary route feedback. A pending scoped QUIC attempt permits
  one ordinary dial for the same peer. A duplicate scoped TCP or QUIC dial for
  the same peer is rejected by the Swarm dial condition. Cancelled IDs still
  count until the Swarm reports a terminal event.

## Transport composition and configuration

The pinned libp2p-quic 0.14.0 `GenTransport` cannot bind a dial socket to an
interface. Its `dial` path either creates an unspecified-address UDP socket or
reuses a listener endpoint, and its fields are private. No fork or upstream
patch is used.

`scoped_quic::transport` wraps the stock `libp2p::quic::tokio::Transport` and
replaces only the dial route while its own intent is installed. Listeners,
ordinary dials, listener address watching and hole punching stay on the stock
transport. Host construction replaces `.with_quic()` with
`.with_other_transport(scoped_quic)` before the scoped TCP adapter and relay
client. `OrTransport` tries the first transport that returns `Ok` for an
address; the QUIC adapter returns `MultiaddrNotSupported` for non-QUIC
addresses and delegates ordinary QUIC dials unchanged.

The scoped client configuration matches libp2p-quic 0.14.0 `Config::new`:
same libp2p-tls client config (`libp2p` ALPN), stateless-reset-key derivation,
supported QUIC version 1, idle timeout 10 s, keep-alive 5 s, 256 bidi streams,
no unidi streams, datagrams disabled, spin disabled, stream receive window
10,000,000, connection receive window 15,000,000, MTU discovery enabled and
handshake timeout 5 s. Discovery selection passes a shorter 100 ms probation
to `dial_scoped_quic_within`. Do not change receive windows or reopen #1269 as
part of this work.

`ScopedConnection` and `ScopedStream` mirror libp2p-quic's `Connection` and
`Stream` over the public quinn API. The PeerID comes from the libp2p TLS
certificate extension using `libp2p_tls::certificate::parse`; the Swarm then
checks it against the expected PeerID. The Identify handshake reports
`wetware/0.1.0` on the scoped connection.

## Endpoint drain, migration and cost

### Close-drain duration

Quinn controls the drain window. `Connection::close_inner` arms the close
timer at `now + 3 * pto(highest_space)`. `pto(space)` is
`RttEstimator::pto_base() + max_ack_delay_for_pto()`. The ack-delay term
applies only to `SpaceId::Data`; its default peer `max_ack_delay` is 25 ms.
`pto_base()` is `get() + max(4 * var, 1 ms)`. A new RTT estimator uses
`initial_rtt` as `latest` (default 333 ms) and `initial_rtt / 2` as `var`
(166.5 ms), so before any RTT sample `pto_base()` is 999 ms and a pending
handshake drains for 2,997 ms. Measured macOS and Linux loopback sockets
closed after 3.001-3.007 s including timer scheduling.

An established connection has RTT samples and Data-space PTO includes the
25 ms default `max_ack_delay`; loopback close drains measured 84.5-94.9 ms.
`Endpoint::close` and receiving a peer `CONNECTION_CLOSE` do not bypass the
close timer; quinn waits for `Timer::Close` to set `State::Drained` and emit
`EndpointEvent::Drained`. Stateless-reset and AEAD-limit error paths can drain
immediately. The scoped transport does not override `initial_rtt`,
`max_ack_delay` or receive windows; changing `initial_rtt` would also change
handshake retransmission timing and stock libp2p-quic parity.

### Resources retained during drain

- The UDP socket remains open and bound to its interface and source port.
  Our bind probes fail while draining and succeed after release.
- Two Tokio tasks remain: the quinn endpoint driver and connection driver.
  The connection driver returns only when proto state reports drained; the
  endpoint driver exits only when `ref_count == 0` and the endpoint connection
  set is empty. The `Drained` event removes the connection set entry.
- Endpoint state, the endpoint receive buffer, proto endpoint connection/CID
  state and connection state remain allocated. The endpoint continues to poll
  the socket and absorb or drop in-flight packets; application handles are
  already dropped.
- The per-endpoint receive buffer is
  `min(max_udp_payload_size, 64 KiB) * max_receive_segments * BATCH_SIZE`,
  with default `max_udp_payload_size = 1472`. In this tree quinn-udp enables
  only the `tracing` feature, so `BATCH_SIZE` is 32 on Linux and 1 on macOS
  (`apple_slow` without `fast-apple-datapath`). `max_receive_segments` is
  `gro_segments()`: 64 on Linux when `UDP_GRO` is accepted (observed on the
  Linux test kernel), otherwise 1; macOS returns 1. That is about 3,014,656
  bytes (2.88 MiB) per draining endpoint on Linux with `UDP_GRO`, 47,104
  bytes (46 KiB) without it, and 1,472 bytes on macOS. Any retained stream or
  connection handle also holds its socket reference.

### Accumulation and bounds

A terminal Swarm error removes the `ConnectionId` from `Streams.scoped`
immediately, freeing the shared scoped budget before quinn's drain finishes.
Repeated cancellation or generation retirement can therefore accumulate
draining endpoints outside the four-attempt admission budget. Each retired
generation retains its socket, tasks and state for the drain window; count is
bounded by attempt rate times drain duration, not by the scoped budget.

The regression
`repeated_retired_generations_accumulate_draining_sockets_outside_budget`
retires eight generations in rapid succession, proves their source sockets
stay bound while `pending_dials()` is `(0, 0)`, admits a ninth generation
while the earlier sockets drain, and then observes all nine sockets released
within 3.004 s on macOS loopback and 3.005 s on Linux loopback. Rapid
interface churn has the same path.
No Host-level cap on draining endpoints is added here; production discovery
scheduling should bound attempt and retirement rates, or a later integration
checkpoint can account for draining endpoints. No quinn timer, receive window
or #1269 frame-retention behavior is changed.

### Migration

The stock libp2p-quic listener sets `ServerConfig::migration(false)`, which
sends `disable_active_migration`. Quinn clients reject a changed server
source address, and a migration-disabled server drops packets from a new
client address. The scoped endpoint never rebinds and has one interface-
bound socket; `ScopedConnection::poll` returns `Pending` and never emits
`StreamMuxerEvent::AddressChange`. The muxer keeps the endpoint for the
connection lifetime; dropping or closing the muxer closes the endpoint and
starts the close-drain path. An address or generation change requires a
fresh attempt.

## Discovery transport selection (internal)

Production discovery schema and bindings are owned separately. This PR does
not edit `capnp/discovery.capnp`, generated bindings or production discovery
types; production `CandidateSink` wiring remains a subsequent integration
checkpoint. The internal `scoped_dial` module (compiled for tests until that
checkpoint) defines `ScopedTransport::{Tcp, QuicV1}`, `DiscoveryCandidate`
and `DiscoveryDials` for qualification. It is not the production wire
representation.

- One candidate carries one destination per eligible transport for the same
  peer, interface index, source address and generation token.
- QUIC v1 is attempted first when eligible. Its probation is 100 ms, which is
  independent of the TCP 50 ms simultaneous-dial policy in #1052.
- Only a recorded `ScopedQuicFailure::TimedOut` probation failure starts one
  TCP fallback attempt with the same peer, index, source and generation.
  `DiscoveryDials::failed` calls `dial_scoped_tcp`; a failed fallback ends the
  candidate, with no retry loop.
- No fallback starts on `WrongPeerId`, policy `Denied`, retirement or child
  cancellation, interface failure, or TLS/handshake errors. The cause is
  recorded by the scoped dial future before it returns, because libp2p wraps
  transport errors in `Either` values that lose the original `io::ErrorKind`.
- Tests that assert QUIC success or an authenticated identity use a longer
  local probation, so scheduler load cannot turn them into timeout cases.

Cancellation and generation retirement also prevent fallback and stale
admission. `ScopedQuicFailure::Cancelled` is never fallback-eligible.
`DiscoveryDials::failed` checks `generation.is_cancelled()` before starting
TCP, `dial_scoped_tcp` rejects a cancelled token synchronously, and scoped TCP
and QUIC admission check the generation token again. The regression
`retirement_after_quic_timeout_or_during_tcp_fallback_starts_no_fallback`
retires a generation after the QUIC timeout was observed but before the
selector consumes it, and again while the TCP fallback is connected and
waiting for Noise. Neither case starts another attempt. Existing late
admission, policy denial and retired-generation tests show stale QUIC results
denied with muxer closure; the Linux driver records zero packets for a reused
interface generation with a stale token.

Measurements (2026-12-24/25): on macOS arm64 loopback, scoped QUIC handshake
3.1-3.9 ms, probation failure 102.2-103.2 ms and TCP fallback establishment
105.9-106.5 ms. In a Debian 13 arm64 container on the same Mac, Linux
loopback measured 5.6 ms, 102.6 ms and 111.7 ms respectively. Linux
network-namespace evidence is below. These are starting values; production
disclosure and candidate scheduling still need coordination with the
`CandidateSink` integration checkpoint.

## Loopback regressions

Run from the repository root on Linux or macOS with the Host build
prerequisites. Fast CI runs the interface, scoped TCP and scoped QUIC suites.

```sh
cargo test --locked -p ww --lib host::scoped_quic:: -- --test-threads=2
cargo test --locked -p ww --lib host::scoped_tcp:: -- --test-threads=2
cargo test --locked -p ww --test stream_dial_selection
```

`host::scoped_quic::` covers authenticated QUIC streams, Identify protocol
compatibility, wrong PeerID and interface rejection, ordinary QUIC route
preservation, child cancellation, late admission denial and muxer closure,
policy denial, shared TCP/QUIC budget and duplicate suppression, retired
generation cleanup, draining-socket accumulation and release, fallback
retirement boundaries, and QUIC/TCP selection and fallback boundaries. The
stock relay reservation and DCUtR upgrade test in `host::scoped_tcp::` runs
with the new QUIC transport in place. `stream_dial_selection` also passes
unchanged.

## Linux network namespaces

The [driver](../tests/scoped_quic_linux.py) runs the ignored
[Linux test](../src/host/scoped_quic/tests/overlap.rs) from the same `ww`
library test binary. It requires a Linux Docker Engine, Linux binary compatible
with the test image's architecture and glibc, Bash, Python 3, jq and a runtime
image with `iproute2`:

```bash
set -euo pipefail
binary=$(cargo test --locked -p ww --lib --no-run --message-format=json |
  jq -er 'select(.reason == "compiler-artifact" and .target.name == "ww" and .profile.test and .executable) | .executable')
image=$(docker build -q - <<'DOCKERFILE'
FROM debian:13-slim
RUN apt-get update && apt-get install -y --no-install-recommends iproute2
DOCKERFILE
)
python3 -u tests/scoped_quic_linux.py "$binary" "$image"
```

The driver places two peers A and B at the same IPv4 address and ports on
separate veth links. Ordinary routing prefers B. It runs peer and hub roles as
UID 65534 and mounts the binary read-only in disposable `--network=none`
containers. `tc` flower filters count UDP packets to the QUIC service, two
stalled ports and a quiet fallback port, count TCP SYNs to the fallback port,
and drop stalled/quiet traffic. Pass/fail observations from a passing run:

1. Scoped QUIC authenticates A and B at the same address. Replacing A's source
   address retires the first generation on the same index; a fresh generation
   authenticates A.
2. Two pending scoped QUIC attempts on A leave both stalled-port counters above
   zero. A scoped connection and an ordinary connection to B stay established.
3. Deleting A's link and moving its source address to B's link, then cancelling
   the generation, ends both pending attempts with the adapter cancellation
   error. B's stalled, TCP SYN, quiet and from-moved counters stay unchanged:
   no retry or close packet reaches B. The ordinary B connection survives
   closing the scoped B connection.
4. A source-only UDP control to B raises B's from-moved counter from 0 to 1
   while its service counter exceeds the pre-control baseline. Reusing A's
   interface index and address for peer C with the stale token records zero
   packets at C; a fresh generation authenticates C.
5. A dual-transport candidate on C authenticates over QUIC with zero TCP SYNs.
   A candidate with quiet QUIC and TCP on C times out over QUIC, then
   authenticates over TCP with C's TCP SYN and quiet counters increased. B's
   leak counters stay at the post-control baseline.

The driver fails on an unexpected outcome or timeout. It removes containers on
exit. It requires a kernel supporting veth, network namespaces, explicit
interface indices, `SO_BINDTOIFINDEX` and `tc` flower with `clsact` and
pass/drop actions. Where a packet matches an earlier `pass` filter, that
packet is not counted by later filters; the driver's source-only control sends
a second datagram to an unfiltered port for the from-moved counter.

## Dependency revisions

Locked direct and transitive revisions used for this qualification:

| Crate | Version | Cargo.lock checksum prefix |
| --- | --- | --- |
| libp2p | 0.57.1 | `9bd752f66522780daa3acfd0103a2dcc` |
| libp2p-core | 0.44.0 | `c2b1a55b9d5e51389db344a609d8c2ff` |
| libp2p-swarm | 0.48.0 | `57ccbe1baeaef036ffde4b265871e11c` |
| libp2p-quic | 0.14.0 | `4f78ca359466657b380e469fe8c04df2` |
| libp2p-tls | 0.7.0 | `01dc85ad2bbc3506502f430a00dd913e` |
| libp2p-tcp | 0.45.0 | `e753c9e69fec40b3687e38a25e34fc5d` |
| libp2p-identity | 0.3.0 | `3d77f16caa4f4d2667a1fad5bb1a3a4a` |
| quinn | 0.11.9 | `b9e20a958963c291dc322d98411f5410` |
| quinn-proto | 0.11.19 | `0e750cca55fe4f0439a15d0bb529da96` |
| quinn-udp | 0.5.16 | `af66907df18639dcf4db56ca65490cab` |
| socket2 | 0.6.3 | `3a766e1110788c36f4fa1c2b71b387a7` |
| ring | 0.17.14 | `a4689e6c2294d81e88dc6261c768b63b` |

Direct dependencies added for the pinned public APIs are `libp2p-tls`,
`quinn` (same feature set as libp2p-quic plus Tokio runtime) and `ring`; they
were already in the lockfile. No dependency fork or patch is present. Recheck
the configuration mirror in `scoped_quic.rs` when upgrading libp2p-quic.

## Qualification gaps

- Deterministic and loopback qualification ran on macOS arm64 and Linux
  (Docker Debian 13 container). Linux network-namespace qualification passed.
  Physical/macOS two-link qualification is not available here: use a disposable
  Mac or VM with two controlled IPv4 segments to repeat overlapping peers,
  address replacement, link removal during handshake, cancellation, index
  reuse, source-only control and TCP fallback isolation. Do not claim physical
  or disconnected-LAN acceptance from these results.
- External NAT and physical two-machine hole punching were not qualified.
  The existing loopback stock relay reservation and DCUtR upgrade test passes
  with the new transport in place; it does not exercise a scoped QUIC
  hole-punch path. No physical NAT or two-machine hole-punch qualification is
  claimed. Production discovery integration, CandidateSink transport schema,
  listener metadata and connectivity feedback remain with their separate
  workstream. Loss, slow links and large peer populations were not measured
  for the 100 ms probation.
- The pinned dependency analysis and tests cover Linux/macOS IPv4 only;
  unsupported targets return `Unsupported` from the scoped QUIC binding path.
- Draining endpoints are bounded in time by quinn's close timer, not in count
  by the scoped admission budget. A fast cancellation or generation-retirement
  loop can retain multiple sockets, tasks and endpoint receive buffers for up
  to about 3 s. This PR records the accumulation and cleanup bound; it does
  not add a Host draining-endpoint cap or production attempt-rate policy.

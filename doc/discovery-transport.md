# Discovery transport admission and stock QUIC dialing

R3 retains interface-scoped discovery and uses **stock `libp2p-quic`** for
discovery-initiated QUIC v1 connections. The stock transport and OS routing
select the outbound interface. Strict interface-scoped QUIC dialing and
endpoint isolation are deferred post-R3 to
[#1338](https://github.com/wetware/ww/issues/1338). Existing interface-scoped
TCP behavior is preserved. Stock discovery activation remains inactive and
this document makes no physical or NAT acceptance claim.

The [schema and bindings](../capnp/discovery.capnp) define a single-transport
`CandidateSink.submit(peerId, destination, transport)` and
`Interface.listenSuffixes`. This slice wires the native Host sink and stock
QUIC dial path. Host listener-suffix and `Connectivity.watch` event production,
the production Survey v1 Cell/PID0 composition, and root/PID0 capability
delivery through `HostDiscovery` are implemented. `HostDiscovery` starts only
when the effective kernel root contains `/boot/discovery.wasm` and the shared
`DiscoveryEndpoint` configuration is not `off`; absence, opt-out, invalid
endpoints and missing extras follow the PID0 ordering. Stock inclusion/CLI
activation and packaging changes remain separate checkpoints.

## CandidateSink admission

`DiscoverySink` in [`src/host/discovery.rs`](../src/host/discovery.rs)
implements the production `CandidateSink` server for one published interface
generation:

- Decode returns through generated bindings and
  `submit_params::Reader::require_transport()`: an omitted field reads `Tcp`,
  explicit `Tcp`/`QuicV1` are accepted, and unknown ordinals fail with
  `Failed` without selecting TCP. `SocketAddress::require_ipv4` rejects IPv6 on
  this IPv4 interface path.
- A dead or retired generation returns a targeted-revocation error
  (`TargetRevoked` through an RPC membrane) before dispatch. Invalid PeerIDs,
  self nominations, zero ports, off-link destinations and network/broadcast or
  multicast destinations fail with `Failed`. Destination eligibility mirrors
  `Interface::on_link` for the generation's local address and prefix length.
- Admission uses one bounded queue per Host (`DISCOVERY_DIAL_QUEUE = 4`) and
  one shared pending budget across scoped TCP and stock QUIC
  (`Streams::begin_scoped`, `MAX_PENDING = 4`). Both reject synchronously with
  `Overloaded` (queue/pending saturation) or `Failed`; no call waits for
  capacity and no retry loop is created. Success acknowledges local admission
  only and never confers identity, membership or execution authority.

## Transport behavior

### Scoped TCP (preserved)

`Net::dial_scoped_tcp` retains its interface-bound adapter: socket device
binding by interface index, source bind, source/device verification during
connect, and cancellation of TCP/Noise/Yamux futures. Four-attempt shared
pending admission, duplicate suppression, stale-generation rejection before
stream admission and established connection lifetime remain unchanged.

### Stock QUIC v1 (R3)

`Net::dial_discovered_quic` constructs an ordinary IPv4
`/udp/<port>/quic-v1` multiaddr and calls `Swarm::dial` on the stock
`.with_quic()` transport. It does not wrap Quinn, use an abstract socket,
create a custom transport adapter, force a new UDP port, or change Quinn
timers or dependencies.

Consequences of using stock behavior:

- **OS routing selects the egress interface and source address.** The
  interface generation authorizes candidate admission and retirement, but a
  QUIC dial is not bound to the hint's interface. On overlapping links, VPNs
  and multihomed hosts, packets can leave through another route and can reach
  a different peer at the same address/port.
- **Expected PeerID verification remains enforced** by libp2p-quic's TLS
  handshake and Swarm's expected-peer check. A route that reaches another
  peer fails with `DialError::WrongPeerId`; it does not admit the wrong
  identity. A route that reaches the intended peer can still connect over a
  different interface than the hint (documented R3 limitation; deferred to
  #1338).
- **Stock endpoint reuse remains.** With the default `PortUse::Reuse`, stock
  libp2p-quic reuses an eligible listener endpoint for an outbound dial when
  its listening address/family matches, and otherwise caches one dialer
  endpoint per socket family. Loopback qualification observed the listener
  port reused as the discovery source port and the cached family source port
  reused across generations. Retiring a discovery generation does not own or
  retire those stock endpoints; strict generation-bound endpoint ownership is
  part of #1338.
- **Duplicate handling and bounded admission are shared with scoped TCP.**
  The pending `ConnectionId` map covers both transports, default Swarm dial
  conditions suppress a second scoped dial for a peer while pending, one
  ordinary route-dial can still proceed after a pending scoped attempt, and a
  stale generation is rejected again in
  `Streams::handle_established_outbound_connection` before the stream handler
  accepts work. Scoped candidate addresses do not seed or back off ordinary
  routes.
- **Pending QUIC cancellation is limited by stock Swarm APIs.** Swarm 0.48
  has no public API to abort an individual in-flight outbound dial. Retiring
  the generation immediately blocks new and stale submissions and causes a
  late authenticated result to be denied (`DialError::Denied`) and its muxer
  closed, but an already-dispatched stock QUIC handshake continues until the
  transport reports success, failure or timeout. Its `ConnectionId` stays in
  the four-attempt pending budget until that terminal event. Established
  connections remain independent of discovery retirement and stay usable.
  The Linux veth qualification records continuing handshake retransmissions
  after generation retirement.

No stock discovery activation, CLI/packaging change or physical acceptance
claim is made here. Production `HostDiscovery` supplies the discovery extras
through root/PID0, honors component-presence gating and the shared
`WW_DISCOVER`/`off` endpoint semantics, and uses `DiscoverySink` per interface
generation; the production delivery test is
[`tests/discovery_delivery.rs`](../tests/discovery_delivery.rs).

## Loopback regressions

Run from the repository root on Linux or macOS with Host prerequisites:

```sh
cargo test --locked -p ww --lib host::discovery::tests:: -- --test-threads=2
cargo test --locked -p ww --lib host::scoped_tcp:: -- --test-threads=2
cargo test --locked -p ww --test stream_dial_selection
```

`host::discovery::tests::` covers:

- sink contract decoding/default/cross-value rejection, IPv4 eligibility,
  invalid/self/ineligible candidates, immediate queue saturation, targeted
  revocation and actual local CandidateSink RPC error mapping;
- stock QUIC authenticated stream bytes, expected PeerID rejection, shared
  TCP/QUIC pending budget and duplicate suppression with one ordinary dial,
  late admission denial after generation retirement, and Host `Net::run`
  admission for both transports through `DiscoveryDialer`;
- stock listener endpoint reuse and per-family cached dialer endpoint reuse
  across generations.

## Linux overlapping-network driver

The [driver](../tests/discovery_quic_linux.py) runs the ignored Linux test
[`src/host/discovery/tests/overlap.rs`](../src/host/discovery/tests/overlap.rs)
in private veth namespaces. Build a Linux test binary and a runtime image with
`iproute2` as in [scoped TCP qualification](scoped-tcp.md#linux-overlapping-links),
then run:

```bash
python3 -u tests/discovery_quic_linux.py "$binary" "$image"
```

Observed passing behavior:

1. Peers A and B both listen on QUIC `10.77.0.9:43144` on separate links.
   The route initially prefers pathb. A direct stock QUIC dial carrying a
   patha generation token for peer A sends packets to B on pathb; expected
   PeerID mismatch rejects the connection (`WrongPeerId`). The driver records
   B's service counter > 0 and A's == 0 (cross-interface traffic limitation).
   This veth step qualifies stock transport routing and identity directly;
   production `CandidateSink` admission is exercised by the following sink
   steps and the loopback regressions.
2. Changing the route to prefer patha lets a fresh production `CandidateSink`
   generation bound to patha authenticate peer A. Retiring that generation
   preserves its established connection, and a stale sink submission sends no
   probe packet.
3. Replacing A's address on the same interface index and admitting a fresh
   generation authenticates A again. Deleting patha and moving the address to
   pathb routes a fresh generation to B at the overlapping address; stale
   probes remain zero.
4. Reusing patha's index and moved address for peer C: the retired generation's
   probe sends zero packets to C, while a fresh generation authenticates C.
   Service/quiet counters are not used for this assertion because earlier
   established connections can be rerouted to C after the route change.
5. A pending stock QUIC handshake to a dropped destination is confirmed by the
   driver before retirement and keeps retransmitting after generation
   retirement; the established C connection survives. New and stale
   submissions through the retired generation are rejected synchronously.

Example passing-run counters (cumulative ingress matches; established
connection protocol traffic can also raise the service counter): the initial
wrong-peer dial delivered 7 service packets to B and 0 to A; routing set to
prefer patha carried the next attempt to A (service 16, B unchanged 7); after
address replacement A progressed to 31 with both probe counters still 0;
after deleting patha and moving the address to pathb, the next attempt carried
B from 7 to 24 and stale-delete probe counters remained 0; the reused-index C
stale generation retained a zero probe counter and the fresh C connection
service counter reached 20; after retiring the C generation, the dropped
quiet-dest counter advanced from 2 to 4 while the established C connection
remained connected (loopback separately verifies post-retirement stream bytes).

The driver fails on unexpected outcomes/timeouts and removes its containers.
It is container-routing evidence, not physical two-machine acceptance.

## Multi-Host container fixture

The [disconnected-LAN fixture](../tests/fixtures/topic/disconnected-lan.md)
and its [driver](../tests/fixtures/topic/disconnected_lan_linux.py) run
separate Host processes with production `Net`, the real Linux interface
observer and multicast Topic, `DiscoverySink`, provider announcement/lookup
and the compiled production discovery Cell across private veth namespaces.
It covers TCP-only, stock QUIC-only and dual-transport cold discovery,
provider registration before and after first contact, authenticated challenge
calls in both directions with unauthorized denial, and TCP partition plus
address replacement/restoration. Recorded evidence and provisional
measurements are in
[disconnected-lan-evidence.txt](../tests/fixtures/topic/disconnected-lan-evidence.txt).

Observed dual-transport behavior in that fixture: both suffixes are
advertised and nominated, but TCP reaches authenticated contact while the
QUIC nomination fails synchronously and no QUIC packets are observed. QUIC
preference/fallback timing therefore remains a qualification gap. The fixture is container
evidence only, does not require Kubo, and does not establish physical #1050
acceptance or stock activation.

# Discovery transport admission and stock SmartDial

Discovery remains interface-scoped for candidate provenance, validation and
generation retirement. The Host accepts one bounded candidate list for a
peer and hands its eligible transport addresses to **one stock libp2p dial**
through the Swarm's `.with_smart_dial()` mode. SmartDial ranks QUIC first and
uses its native staggered TCP fallback; Wetware does not implement a fallback
scheduler. Both discovery-initiated and ordinary application dials use the
same stock SmartDial path, and OS routing selects the outbound interface for
both TCP and QUIC. Wetware owns discovery policy and admission, libp2p owns
connection establishment and transport selection, and the OS owns routing.
Strict outbound interface confinement has been withdrawn as an R3
requirement; it may be revisited upon demonstrated need, preferably through an
upstream libp2p improvement. Stock discovery is enabled by default when the
effective FHS includes `/boot/discovery.wasm`, with explicit
`--discover <ADDR|off>` over `WW_DISCOVER` and the ratified default. This
document makes no physical or NAT acceptance claim.

The custom interface-scoped TCP transport (`src/host/scoped_tcp*`, its Linux
driver and `doc/scoped-tcp.md`) has been removed. Ordinary TCP uses the stock
`.with_tcp(...)` transport; `Streams` no longer carries a TCP dispatch path.
Discovery's interface generation still decides whether a candidate is
eligible and whether a pending attempt has been retired; it does not bind the
outbound TCP or QUIC socket to an interface index.

The [schema and bindings](../capnp/discovery.capnp) define
`CandidateSink.submit(peerId :Data, candidates :List(Candidate))` and
`Interface.listenSuffixes`. `Candidate` has fresh type ID
`0xf1a4f4ed2b45afb4` and `CandidateSink` has fresh interface ID
`0xfefa1b3e2056ea3b`; both earlier layouts are retired without compatibility
methods or adapters. Host listener-suffix and `Connectivity.watch` event
production, the production Survey v1 Cell/PID0 composition, and root/PID0
capability delivery through `HostDiscovery` are implemented. `HostDiscovery`
starts only when the effective kernel root contains `/boot/discovery.wasm`
and the shared `DiscoveryEndpoint` configuration is not `off`; absence,
opt-out, invalid endpoints and missing extras follow the PID0 ordering. Stock
FHS inclusion, `--discover` resolution, opt-out propagation and effective
whiteout/absence handling are part of stock activation.

## CandidateSink admission

`DiscoverySink` in [`src/host/discovery.rs`](../src/host/discovery.rs)
implements the production `CandidateSink` server for one published interface
generation:

- Decode accepts a nonempty list of at most `MAX_CANDIDATES = 8` `Candidate`
  values. Each candidate's `candidate::Reader::require_transport()` accepts
  explicit `Tcp` and `QuicV1` and rejects unknown ordinals with `Failed`
  without selecting TCP; an unset Cap'n Proto enum field still reads as
  `Tcp` (tested at the raw binding and Host admission layers).
  `SocketAddress::require_ipv4` rejects IPv6 on this IPv4 interface path.
- A dead or retired generation returns a targeted-revocation error
  (`TargetRevoked` through an RPC membrane) before dispatch. Empty or
  oversized lists, invalid PeerIDs, self nominations, zero ports, off-link
  destinations and network/broadcast or multicast destinations fail with
  `Failed`. Every destination in the list is checked against the generation's
  `Interface::on_link` local address and prefix length before any address is
  dispatched.
- Admission uses one bounded queue per Host (`DISCOVERY_DIAL_QUEUE = 4`) and
  one pending discovery budget (`Streams::begin_discovery`,
  `MAX_PENDING = 4`), counting one submitted candidate list as one pending
  attempt. Both reject synchronously with `Overloaded` (queue/pending
  saturation) or `Failed`; no call waits for capacity and no retry loop is
  created. A repeated nomination for a peer whose dial is still pending is
  rejected by the Swarm's default `DisconnectedAndNotDialing` condition when
  capacity remains, and by the pending budget first when all four attempts are
  occupied. The four-attempt budget bounds pending submissions/`ConnectionId`s,
  not transport sockets: one submission may carry up to eight addresses and
  stock SmartDial constructs a dial future for each address before selecting
  the first success. The theoretical worst case is `4 * 8 = 32` TCP dial
  futures/sockets across four full submissions (the fixture's two-candidate
  lifecycle case observed four TCP SYN-SENT sockets and one cached QUIC
  dialer endpoint). The Swarm's 16-pending-outbound limit counts
  `ConnectionId`s, not these per-address sockets. Success acknowledges local
  admission only and never confers identity, membership or execution
  authority.

## Transport behavior

### One stock SmartDial DialOpts

`Net::dial_discovered` converts each eligible candidate to an ordinary
`/ip4/<ip>/tcp/<port>` or `/ip4/<ip>/udp/<port>/quic-v1` multiaddr,
deduplicates addresses, and calls `Swarm::dial` once with
`DialOpts::peer_id(peer).addresses(addresses).build()`. The default
`DisconnectedAndNotDialing` condition and `PortUse::Reuse` are retained. The
Swarm in [`src/host.rs`](../src/host.rs) is built with `.with_smart_dial()`;
no per-dial concurrency override is installed. SmartDial ignores the global
dial concurrency factor, so the previous global factor of 1 and the ordinary
stream override of 2 were removed. The Host's existing connection limits
still count pending outbound `ConnectionId`s (16); the discovery pending map
is a separate four-submission budget, while per-candidate transport sockets
can exceed one per submission (see above).

SmartDial's stock ranking and delays apply to the whole address list. Within
a private/link-local group the first QUIC address starts immediately and each
additional QUIC address adds the 30 ms private QUIC stagger; TCP starts after
the last QUIC delay plus the 30 ms private TCP delay, and extra TCP addresses
are staggered by that delay. Public groups use a 250 ms stagger. Addresses
without an IP component are classified private/public by the stock
`is_global_addr` rule (memory/no-IP names are private; localhost DNS is
global), then start at the group's "other" delay (100 ms private, 1000 ms
public) after the group's QUIC/TCP base delay. Application stream dials from
`Streams::poll` use the same Swarm configuration and retain their explicit
address list, empty-list failure and `ordinary_condition` duplicate behavior.
Kademlia, relay and DCUtR keep their own `DialOpts` and conditions; they do
not install a separate fallback scheduler.

### Routing, identity and endpoint reuse

- **OS routing selects the egress interface and source address.** The
  interface generation authorizes candidate admission and retirement, but a
  discovery dial is not bound to the hint's interface for either TCP or QUIC.
  On overlapping links, VPNs and multihomed hosts, packets can leave through
  another route and can reach a different peer at the same address/port.
- **Expected PeerID verification remains enforced, on the first completed
  transport.** QUIC's TLS handshake and the TCP/Noise handshake authenticate
  the remote identity and Swarm checks the expected PeerID. A route that
  reaches another peer fails with `DialError::WrongPeerId`; it does not admit
  the wrong identity. SmartDial returns on the first transport that completes
  and cancels the rest, so a wrong-peer target can preempt later candidates;
  a mixed candidate list is not a per-candidate fail-closed filter, and an
  all-wrong list fails without connecting. A route that reaches the intended
  peer can still connect over a different interface than the hint: discovery
  on one interface does not guarantee unicast connection establishment
  through that interface. That ordinary OS-routing behavior is accepted for
  R3.
- **Stock endpoint reuse remains.** With the default `PortUse::Reuse`, stock
  libp2p-quic reuses an eligible listener endpoint for an outbound dial when
  its listening address/family matches, and otherwise caches one dialer
  endpoint per socket family. Loopback qualification observed the listener
  port reused as the discovery source port and the cached family source port
  reused across generations; the Linux multi-Host fixture observed one cached
  QUIC dialer UDP socket reused across four concurrent pending attempts.
  Retiring a discovery generation does not own or retire those stock
  endpoints. Generation-bound endpoint ownership and strict outbound
  interface confinement are not R3 requirements and may be revisited upon
  demonstrated need, preferably upstream.
- **Duplicate handling and bounded admission.** The pending `ConnectionId`
  map covers each multi-address discovery submission. Default Swarm dial
  conditions suppress a second discovery dial for a peer while its first dial
  is pending, one ordinary route-dial can still proceed after a pending
  discovery attempt, and a stale generation is rejected again in
  `Streams::handle_established_outbound_connection` before the stream handler
  accepts work. Discovery candidate addresses do not seed or back off
  ordinary routes; ordinary stream dialing remains usable while discovery is
  pending. Observability counters are boundary-specific: the fixture
  `ObservingSink` increments attempted/failed before delegating to production
  admission and counts candidates per transport, while the production Cell's
  `sink_attempted` counts one nomination per peer advertisement.
- **Pending cancellation is limited by stock Swarm APIs.** Swarm 0.48 has no
  public API to abort an individual in-flight outbound dial. Retiring the
  generation immediately blocks new and stale submissions and causes a late
  authenticated result to be denied (`DialError::Denied`) and its muxer
  closed, but an already-dispatched stock QUIC or TCP handshake continues
  until the transport reports success, failure or timeout. Its
  `ConnectionId` stays in the four-attempt pending budget until that terminal
  event. Established connections remain independent of discovery retirement
  and stay usable. The Linux veth and multi-Host qualifications record
  continuing handshakes and sockets after generation retirement and the
  absence of an admitted connection; the loopback
  `discovery_rejects_late_admission_after_generation_retirement` test directly
  asserts `DialError::Denied` when a blocked handshake completes after
  retirement.

### Resource and lifecycle expectations

- Four pending discovery submissions bound pending `ConnectionId`s (the
  discovery pending map); the Swarm's separate connection limits also bound
  pending outbound connections.
- Each submission may supply up to eight eligible addresses.
- SmartDial may create up to 32 individual discovery dial futures across four
  full submissions, with stock staggered initiation; the 16-pending-outbound
  connection limit counts `ConnectionId`s, not these per-address futures.
- The previous dial concurrency factor is ineffective under SmartDial, which
  applies at Swarm scope; the global factor and ordinary per-dial override
  were removed.
- Pending handshakes may retain resources after discovery generation
  retirement until stock transport termination; established connections
  remain independent and usable.
- Discovery on one interface does not guarantee unicast connection
  establishment through that interface.

Measured behavior is distinct from the theoretical bound: the lifecycle
fixture (four pending submissions with two candidates each) observed four TCP
SYN-SENT sockets, one cached QUIC dialer endpoint, +4 fds and about 1 MiB RSS
at peak; the 32-dial worst case is not exercised. No bespoke scheduler,
additional configuration knob or extensive benchmark campaign is added to
restore prior transport behavior.

## CandidateSink contract change and Bariloche handoff

The exact alpha schema change is:

```capnp
struct Candidate @0xf1a4f4ed2b45afb4 {
  transport @0 :Transport;
  destination @1 :SocketAddress;
}

interface CandidateSink @0xfefa1b3e2056ea3b {
  submit @0 (peerId :Data, candidates :List(Candidate)) -> ();
}
```

`CandidateSink` previously used `@0xb95ccb7e0f6ca6f5` with
`submit(peerId, destination, transport)`; the pre-transport layout used
`@0x903644046d2ae01c`. Both old IDs are retired: there are no compatibility
methods, adapters or negotiation. A submission carries one peer and a
nonempty list of at most 8 candidates; each candidate has an IPv4 destination
and `Tcp`/`QuicV1` transport (an unset enum field reads as `Tcp`; unknown
ordinals fail `Failed`). The Host validates generation liveness, on-link
eligibility, PeerID/self, port and address rules atomically, then passes one
deduplicated address list to one stock SmartDial `DialOpts`.

**Stock activation integration:** The activation path preserves Bismarck's
root/PID0 discovery capability delivery (#1351) and Denver's stock SmartDial
contract (#1358); `HostDiscovery`, `DiscoverySink::new` and `DiscoveryDialer`
constructor contracts are unchanged. Stock activation adds explicit
`--discover` precedence over `WW_DISCOVER` and the default
`228.8.8.8:8822`, includes `/boot/discovery.wasm` in the stock FHS, preserves
absence-first and opt-out ordering in Host and PID0, and forwards the
canonical effective endpoint as `WW_DISCOVER`. It uses the current bounded
candidate-list contract and introduces no retired IDs, scoped TCP transport or
compatibility machinery.

Production `HostDiscovery` supplies the discovery extras through root/PID0,
honors component-presence gating and the shared `WW_DISCOVER`/`off` endpoint
semantics, and uses `DiscoverySink` per interface generation. Physical
disconnected-LAN acceptance remains under
[#1050](https://github.com/wetware/ww/issues/1050). The production delivery test
is [`tests/discovery_delivery.rs`](../tests/discovery_delivery.rs).

## Loopback regressions

Run from the repository root on Linux or macOS with Host prerequisites:

```sh
cargo test --locked -p ww --lib host::discovery::tests:: -- --test-threads=2
cargo test --locked -p ww --lib host:: -- --test-threads=1
cargo test --locked -p ww --test stream_dial_selection
```

`host::discovery::tests::` covers:

- sink contract list decoding, transport rejection, IPv4 eligibility,
  bounded/empty/invalid/self/ineligible candidates, immediate queue
  saturation, targeted revocation and actual local CandidateSink RPC error
  mapping;
- stock SmartDial QUIC preference and native TCP fallback under silent QUIC
  loss, deterministic wrong-PeerID rejection on each transport and on a
  combined all-wrong list, authenticated stream bytes, established lifetime,
  shared TCP/QUIC pending budget and duplicate suppression with one ordinary
  dial, ordinary stream progress while discovery is pending, stale-discovery
  failure and connection-limit admission denial not draining an ordinary
  queued stream, explicit Connect duplicate/inbound completion, late
  admission denial after generation retirement, handshake-timeout budget
  release, Host `Net::run` admission for both transports through
  `DiscoveryDialer`, and the stock relay reservation + DCUtR direct upgrade;
- stock listener endpoint reuse and per-family cached dialer endpoint reuse
  across generations.

The removed `scoped_tcp` test module's still-relevant transport regressions
were ported to `host::discovery::tests::` (ordinary-stream failure and
admission-limit cases, explicit Connect duplicate/inbound cases, and the
relay/DCUtR direct-upgrade test) rather than left deleted. `host::` also runs
the existing delayed-dial/Connect, route-withdrawal, peer-store,
listener-withdrawal, relay state-machine and Kademlia regression coverage.
Two historical test assumptions were aligned with stock SmartDial semantics
rather than production behavior: a stale non-IP route is now ranked behind
the live IP route (the fallback test uses a refusing loopback TCP route in the
same ranked group), and the failed-relay memory address test observes
SmartDial's 100 ms private "other" stagger in real time. No production
behavior was changed to accommodate either test.

## Linux overlapping-network driver

The [driver](../tests/discovery_quic_linux.py) runs the ignored Linux test
[`src/host/discovery/tests/overlap.rs`](../src/host/discovery/tests/overlap.rs)
in private veth namespaces. Build a Linux `ww` test binary and a runtime image
with `iproute2` (the repository's `ww-quic-runtime:local` image has been used),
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

A local passing run showed the wrong-peer dial delivering 7 service
packets to B and 0 to A; route prefer patha carried the next sink attempt to A
(service 15, B unchanged 7); address replacement reached A at 28 with both
probe counters still 0; the pathb generation reached B at 22; the reused-index
C stale generation kept its probe counter at 0 and a fresh C connection
reached service 20; after retiring the C generation, the dropped quiet-dest
counter advanced from 2 to 4 while the established C connection remained
connected (loopback separately verifies post-retirement stream bytes).

The driver fails on unexpected outcomes/timeouts and removes its containers.
It is container-routing evidence, not physical two-machine acceptance.

## Multi-Host container fixture

The [disconnected-LAN fixture](../tests/fixtures/topic/disconnected-lan.md)
and its [driver](../tests/fixtures/topic/disconnected_lan_linux.py) run
separate Host processes with production `Net`, the real Linux interface
observer and multicast Topic, `DiscoverySink`, provider announcement/lookup
and the compiled production discovery Cell across private veth namespaces.
It covers TCP-only, stock QUIC-only, dual healthy, silent UDP loss, immediate
QUIC failure, identity mismatch, partition/restoration, generation retirement
and cancellation, concurrent fan-out, pending sockets, handshake lifetimes and
repeated nominations. Recorded evidence and provisional measurements are in
[disconnected-lan-evidence.txt](../tests/fixtures/topic/disconnected-lan-evidence.txt).

In the cold-discovery scenarios the fixture records one bounded candidate
list per peer and one production SmartDial submission per side; identity and
lifecycle add direct production `DiscoverySink` submissions on isolated
groups. In the dual healthy scenario QUIC is ranked first, but TCP starts
after the stock private stagger while QUIC is still pending: whichever
transport establishes first wins, so simultaneous cross-dial can report TCP
if the TCP handshake completes before QUIC. The silent UDP loss
scenario drops QUIC ingress on both Hosts and reaches authenticated contact
over TCP after the native 30 ms private stagger; the closed-quic scenario
advertises a QUIC suffix with no listener and falls back after immediate
failure; the identity scenario submits a wrong expected PeerID to production
`DiscoverySink` on isolated groups and observes no admitted connection (its
unit tests assert terminal `WrongPeerId`; fixture admission acknowledgement is
not a terminal dial result); the lifecycle scenario measures four concurrent
pending two-candidate attempts (four TCP SYN-SENT sockets and one cached QUIC
dialer endpoint), bounded admission, duplicate suppression, stale submission
rejection, sockets surviving retirement until release, and final
disconnected Hosts. The loopback `discovery_rejects_late_admission_after_generation_retirement`
test asserts terminal `DialError::Denied` directly; the fixture's lifecycle
evidence for late denial is indirect (no established connection or connected
event on A, final B disconnected). The fixture's `contact_transports` field
is conservative: TCP when an established TCP socket is observed, otherwise
QUIC inferred from traffic plus authenticated connectivity; raw `ss` socket
lines are recorded because multiple transports can coexist. These are
container observations, not physical #1050 acceptance; the fixture uses the
fixture P3 executor and does not exercise stock CLI/FHS/PID0 activation.

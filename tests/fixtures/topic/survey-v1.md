# Survey v1 protocol and discovery Cell checkpoint

This fixture implements the ratified Survey v1 wire contract and ordinary P3
Cell behavior. It supersedes the wiring comparison in [survey-wire-review.md](survey-wire-review.md)
for the protocol contract; the compact framing experiment remains as
comparative research evidence. No stock discovery activation, packaging
changes or PeerStore changes are included; ordinary OS routing is accepted
for R3 and strict outbound interface confinement is withdrawn. Production
root/PID0 discovery-extra delivery is implemented in the Host delivery slice.

## Wire contract

Full packed Cap'n Proto uses the standard bounded decoder
(`traversal_limit_in_words = 128`, `nesting_limit = 4`, maximum frame 512
bytes, trailing data and truncation rejected). The fixture records the schema in
[survey_v1_fixture.capnp](survey_v1_fixture.capnp). The ratified wire structs
are promoted to the shared [discovery schema](../../../capnp/discovery.capnp)
and the ordinary production Cell lives in [std/discovery](../../../std/discovery/).

```capnp
struct Advertisement {
  peerId @0 :Data;
  transports @1 :List(Data);
}

struct Packet {
  request @0 :Bool;
  distance @1 :UInt8 = 32;
  origin @2 :UInt32;
  advertisement @3 :Advertisement;
}
```

The root struct has one data word and one pointer word (verified by
`root_layout() == (1, 1)`). The request indicator, distance and 32-bit origin
share that first data word. The optional advertisement is behind a separate
pointer.

- The multicast group and port select the namespace; no namespace field is
  carried on the wire.
- `distance = 32` is ordinary full-coverage Survey. Responders accept
  `0..=32` and test `((local_origin XOR requester_origin) >> d) == 0`,
  or true for `d = 32`. Origins are independent random 32-bit values,
  stable throughout a sweep. The origin is independent of the PeerID.
- Message shapes are request-only (`request = true`, no advertisement),
  advertisement-only (`request = false`, advertisement present), and combined
  (`request = true`, advertisement present). Request-only has no PeerID and
  no TCP/QUIC port; self request reflection is suppressed by matching origin.
- `Advertisement.peerId` is a stable binary PeerID (2–64 bytes).
  `transports` is a nonempty bounded list (at most 8, each at most 16 bytes)
  of binary multiaddr suffixes. Accepted suffixes are exactly
  `/tcp/<nonzero port>` (`06` + u16 big-endian) and
  `/udp/<nonzero port>/quic-v1` (`91 02` + u16 big-endian + `cd 03`).
  A suffix cannot contain a host, zone or `/p2p` identity. The Cell combines
  the observed UDP source IP with each suffix port; the observed UDP source
  port is not used. The Host sink fixes interface generation, transport
  eligibility and dial authority.
- The standard decoder still unpacks the complete frame. Keeping request,
  distance and origin together lets the Cell check eligibility and presence
  of the advertisement pointer before traversing the advertisement fields.
  Request-only ineligible packets return before advertisement traversal;
  combined packets always validate and process their advertisement for passive
  nomination and suppression and skip only reply scheduling when ineligible.
  Future bounded prefix unpacking is a documented opportunity, not implemented.

### Wire vectors

Sample request-only (`request = true`, distance 32, origin `0x01020304`,
no advertisement), 13 bytes:

```text
1003500101f101040302010000
```

Sample advertisement-only (request false, distance 32, origin `0x01020304`,
PeerID `12 20 02×32`, `/tcp/2025`), 63 bytes:

```text
100c500101f00403020140023105120111150eff12200202020202020302020202020202020202020202020202020202020202020203020211011a070607e9
```

Sample combined (request true, distance 24, origin `0x01020304`, PeerID
`12 20 03×32`, `/tcp/2025` and `/udp/2026/quic-v1`), 75 bytes:

```text
100e500101f3013804030201400231051201111516ff12200303030303030303030303030303030303030303030303030303030303030303030311051a110532070607e93f910207eacd03
```

Suffix decoding examples: `/tcp/2025` = `06 07 e9`; `/udp/2025/quic-v1`
= `91 02 07 e9 cd 03`.

## Cell behavior

The ordinary P3 Cell receives only fixture `interfaces`, `connectivity`,
`config` and `control` extras. It has no Router, socket, Runtime, network,
routing, identity or stat capability. `interfaces.watch()` supplies complete
revisioned snapshots with generation, `Topic(Datagram)`, `SurveySink`, and
`listenSuffixes`; `connectivity.watch()` supplies the Host-wide connected
Boolean. The fixture's local `SurveySink` schema submits PeerID, transport (TCP or
QUIC v1), and destination socket address for this fixture-local protocol.
The production Cell uses the production bounded `CandidateSink` list
contract; the Host `DiscoverySink` validates each list and submits one stock
SmartDial dial, so QUIC is preferred with native staggered TCP fallback.

| Event or input | Behavior |
| --- | --- |
| Snapshot generation added | Subscribe immediately, preserve listen-first behavior, schedule startup timer. |
| Snapshot generation existing | Listener-only changes update advertisement inputs; existing grant and subscription are preserved. |
| Snapshot generation removed | Cancel and await subscription cleanup; late events are ignored. |
| Invalid listen suffix, fresh generation | Row is dropped before subscribing; no subscription churn; the Cell continues. |
| Invalid listen suffix, existing generation | Update is dropped; previous suffixes and grants are preserved; the Cell continues. |
| Pending reply, listener withdrawn before deadline | The deadline recheck drops the pending reply; no advertisement with empty transports is emitted. |
| Watch/control failure | Terminal failure cancels live subscriptions and exits cleanly. Transient failure (e.g. Overloaded) re-arms from the last known revision — a stale revision answers immediately, so no update is lost; four consecutive failures shut down cleanly. |
| Startup timer | At end of jitter (ratified provisional default 0–20 ms, 2026-12-24; measured comparison variants 0–14 ms and 5–20 ms), recheck mode and listeners. No outbound packet is sent before startup completes. |
| Passive (connected true) startup | Send advertisement-only when eligible; stay silent and listening when `listenSuffixes` is empty. |
| Active (connected false) startup | Send combined request/advertisement when eligible; request-only without an eligible listener. |
| Active retries | Bounded offsets relative to activation (`[100, 250, 500, 1000, 2000, 4000]` ms default), coalesced on late clocks; stop immediately on connected=true; restart on false. |
| Periodic refresh | Advertisement-only every 15–30 s per eligible generation, independent of requests and mode. |
| Request received | If started, eligible, listener nonempty and no reply pending, schedule advertisement after random 0–40 ms. Duplicate requests while pending coalesce. |
| Advertisement received | Nominate every suffix transport using source IP + suffix port. Count distinct PeerID advertisements received while a reply is pending; cancel after three. Self packets are ignored. |
| Combined ineligible request | Advertisement still validated, counted for suppression and nominated; no reply scheduled. |
| Capacity exhaustion | `Topic.publish` and `SurveySink.submit` return explicit `Overloaded` immediately. Cell drops that work, counts saturation, emits rate-limited warnings, and does not retry immediately. |
| Revocation/epoch | `TargetRevoked`/`StaleEpoch` classified separately from saturation/invalid input. Topic revocation stops further publication; sink revocation stops nominations while receive continues. |
| Shutdown | Explicit subscription `cancel()` and `wait()` per live generation, metrics report on measure mode, clean exit. |

Counters are fixed-cardinality aggregates (inbound valid/malformed/ineligible/
self, requests scheduled, replies suppressed, publish and sink attempts/
admitted/saturated/revoked/invalid/failed, warnings emitted, subscriptions
started/cancelled). Saturation warnings are rate-limited by a configurable
interval (default 1000 ms virtual time) and include the number of dropped
operations since the previous warning. No routine per-packet logs exist.

## Qualification

Native tests in [survey_v1_tests.rs](src/survey_v1_tests.rs) cover schema
layout, wire vectors, bounds and malformed frames, early eligibility,
origin XOR distances, startup variants, active/passive startup, reply delay
and three-distinct suppression, duplicate/self advertisements, TCP/QUIC
suffix nominations, retries/resume, listener updates, overload counters and
warnings, revocation and malformed isolation. The three published wire
vectors are pinned with exact assertions. The startup/deadline recheck drops
a pending reply when the listener is withdrawn before the deadline, and a
contrast run shows the retained listener sending the reply.

Controlled P3 tests in [survey_v1.rs](host/datagram/tests/survey_v1.rs)
launch the compiled component with multiple interface snapshots and
connectivity updates. They verify:

- multi-interface passive advertisements and active combined/request-only
  packets with per-interface suffix lists;
- listener-only changes preserve both subscriptions (`subscriptionsStarted=2`,
  `subscriptionsCancelled=0`), update advertisement replies, and handle
  additions/withdrawals and empty listener lists;
- TCP and QUIC v1 candidates derive destination IPs from the observed source
  IP and stay on the receiving interface generation;
- generation removal cancels only the removed subscription; the healthy one
  continues;
- publish queue saturation, sink capacity saturation, rate-limited warnings,
  recovery, invalid destination rejection and revocation stay distinct;
- reply suppression after three distinct advertisements and duplicate
  advertisements; and
- two internally connected passive groups recover across a 40 s virtual
  partition via independent refresh advertisements without requests or PeX;
- a submission suspended at the sink boundary is rejected by the epoch
  retirement, completed admissions remain final, and receiving continues;
- snapshot replacement with a fresh generation cancels the old generation and
  adopts the new one without a Cell restart;
- invalid listen suffixes are isolated (fresh rows dropped before
  subscribing; listener-only updates preserve previous suffixes) without
  killing the Cell;
- retirement under load drops pending replies and retry sequences while the
  healthy peer keeps its own schedule; and
- a transient watch failure (Overloaded) re-arms from the last known revision
  without losing the update or the subscription.

The receive inbox is a bounded fixture queue (32 events, drop-on-full,
counted in measure mode); deterministic saturation through the RPC path is
not qualified, and engine/RPC boundedness is covered by the decode limits
and the overload tests.

The generation contract is ratified (2026-12-24): listener-only updates
preserve the generation and grants; capability replacement requires a fresh
generation; recovery after revocation requires a fresh generation; revoked
authority never silently reactivates. Same-generation capability replacement
is not implemented and is contractually unreachable: the production server
never reuses a generation key
(`InterfaceView::next()`), and replacement issues a fresh pair in one
revision.

Measurements are separated from simulation. Native engine simulation
(1,000 seeds per case, virtual milliseconds, no network/auth/dial cost)
produced:

| Scenario | Jitter | First send p50/p95/p99 | Candidate p50/p95/p99 | Mutual p95 | Frames | Bytes | Requests |
| --- | --- | --- | --- | ---: | ---: | ---: | ---: |
| Cold start | 0–20 ms (default) | 14 / 20 / 20 | 14 / 20 / 20 | 20 | 2.02 | 131.6 | 2.0 |
| Join established | 0–20 ms (default) | 10 / 20 / 20 | 30 / 51 / 57 | 51 | 2.00 | 129.5 | 1.0 |
| Cold start | 0–14 ms | 10 / 14 / 14 | 10 / 14 / 14 | 14 | 2.03 | 132.2 | 2.0 |
| Cold start | 5–20 ms | 16 / 20 / 20 | 16 / 20 / 20 | 20 | 2.01 | 131.3 | 2.0 |
| Join established | 0–14 ms | 7 / 14 / 14 | 27 / 47 / 52 | 47 | 2.00 | 129.5 | 1.0 |
| Join established | 5–20 ms | 13 / 20 / 20 | 32 / 54 / 58 | 54 | 2.00 | 129.5 | 1.0 |

The ratified 0–20 ms default meets the 20 ms first-send reference; the
0–14 ms variant gives lower candidate/mutual times. Join times include the
randomized 0–40 ms reply delay. Requests avoided (mean `replies_suppressed`)
is 0.00 in this two-peer simulation — the three-distinct suppression
threshold is unreachable with two peers; suppression itself is qualified by
the dedicated native and P3 tests. Peak single-round traffic: 3 frames /
197 bytes (cold start), 2 frames / 130 bytes (join). Compatible-contact p95
(200 ms target) is not modeled here: authentication/dialing latency is
measured in the transport and physical qualification slices.

Actual compiled P3 Cell scheduler measurement (32 generations per variant,
debug Host fixture, release Wasm, fixture virtual clock):

| Variant | Jitter p50/p95/max | Advance wall p50/p95 | State / encode / publish over 32 cycles |
| --- | --- | --- | --- |
| 0–20 ms (default) | 12 / 20 / 20 ms | 485 / 822 µs | 355 / 352 / 5,139 µs |
| 0–14 ms | 8 / 14 / 14 ms | 382 / 525 µs | 249 / 275 / 4,087 µs |
| 5–20 ms | 11 / 19 / 20 ms | 343 / 423 µs | 173 / 231 / 3,398 µs |

Values are medians of three consecutive runs on the debug Host fixture with
the release Wasm component; an earlier isolated run measured 284–300 µs
advance wall and ~120–160 µs state, so absolute wall values vary with host
load. The advance wall includes fixture command/progress RPC and Host
publish admission; Cell state is about 5–8 µs/cycle, encode about 7–10
µs/cycle, and the Host publish path is about 95–135 µs/cycle. These are
fixture absolute values, not production budgets. The 0–20 ms row was
recorded 2026-12-24 under the same three-run protocol; its jitter
percentiles are deterministic (virtual clock, fixed seed), while its
absolute wall values reflect that session's host load.

## Production Cell qualification

The production component in `std/discovery` runs the same packed wire contract
with shared discovery bindings and WASI-clock/random runtime inputs. Its
native tests pin the three published wire vectors, layout, bounds, eligibility,
active/passive startup, suppression, retries, refresh, overload and revocation.
Controlled P3 tests in
[discovery_cell.rs](host/datagram/tests/discovery_cell.rs) launch the compiled
production component against the production `InterfaceView`,
`ConnectivityView`, `DatagramTopic` and native `CandidateSink` servers. They
verify active startup retries and compatible-contact stop, passive
advertisement and TCP/QUIC v1 nomination, listener updates and withdrawal,
immediate overload recovery and independent runtime origins. PID0 composition
tests in `std/kernel` verify absence disables discovery without requiring
authority and that activation spawns with only the two discovery extras,
peer metadata, `WW_ROOT` and forwarded `WW_DISCOVER`.

## Deferred slices and qualification gaps

- Production `Packet`/`Advertisement` schema, the `std/discovery` production
  Cell, PID0 launch/composition of an operator-selected `/boot/discovery.wasm`,
  native `CandidateSink` admission, and stock SmartDial discovery dialing
  (QUIC preference with native staggered TCP fallback) are implemented with
  opt-in root/PID0 delivery; stock FHS discovery remains inactive. Host
  listener-suffix and connectivity event production are implemented in the
  production Host runtime.
- Discovery submits one bounded single-peer candidate list to the production
  Host, which uses one stock SmartDial dial. The custom scoped TCP transport
  was removed; ordinary OS routing is accepted for R3 and strict outbound
  interface confinement is withdrawn as an R3 requirement (it may be
  revisited upon demonstrated need, preferably upstream). Overlapping physical
  networks and strict transport isolation remain qualification gaps. This
  fixture verifies both suffixes are advertised and nominated; it does not
  dial either transport.
- Optional staging/signed-inventory support for `/boot/discovery.wasm`, PID0
  default/opt-out environment handling, and Host component-presence/endpoint/
  opt-out gating and capability delivery are implemented without changing the
  stock FHS. Stock installation, `--discover` CLI precedence and default stock
  activation remain deferred to the activation slice.
- Multi-Host Linux namespace/veth container evidence for the production Cell,
  Host sink, LAN provider discovery and authenticated Vat calls is recorded in
  [disconnected-lan.md](disconnected-lan.md) and
  [disconnected-lan-evidence.txt](disconnected-lan-evidence.txt). It covers
  TCP-only, QUIC-only, dual healthy, silent UDP loss, immediate failure,
  identity mismatch, partition/restoration, retirement/cancellation,
  concurrent fan-out, pending sockets, handshake lifetimes and repeated
  nominations. It is container evidence only; stock activation plus physical
  #1050 acceptance remain deferred.
- Physical disconnected-LAN acceptance remains open under #1050. This
  fixture's controlled Topics and loopback tests are not physical evidence.
- Numerical limits and timings remain provisional. Application counters
  exclude transport, allocator and Wasm memory retention.

## Reproduction

```sh
make -f Makefile -f tests/fixtures/topic/probe.mk topic-probe discovery-cell
cargo test --locked --manifest-path tests/fixtures/topic/Cargo.toml --lib
cargo test --locked --manifest-path std/discovery/Cargo.toml
manifest=tests/fixtures/topic/host/Cargo.toml
DISCOVERY_WASM="$PWD/std/discovery/bin/discovery.wasm"
TOPIC_WASM="$PWD/target/wasip3/wasm32-wasip3/release/topic_probe.wasm"
cargo test --locked --manifest-path "$manifest" --test fanout \
  datagram::tests::survey_v1:: -- --test-threads=1
cargo test --locked --manifest-path "$manifest" --test fanout \
  datagram::tests::discovery_cell:: -- --test-threads=1
cargo test --locked --manifest-path "$manifest" --test fanout \
  datagram::tests::survey_v1::v1_p3_scheduler_timing_measurement \
  -- --ignored --exact --nocapture --test-threads=1
```

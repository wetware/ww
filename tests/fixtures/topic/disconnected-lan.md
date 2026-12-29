# Multi-Host disconnected-LAN container fixture

This fixture qualifies the production discovery Cell and Host networking
components across multiple independent Host processes in private Linux
network namespaces. It is container/veth evidence for
[#1043](https://github.com/wetware/ww/issues/1043) and a reproducible input to
[#1050](https://github.com/wetware/ww/issues/1050); it is **not** physical
two-machine disconnected-LAN acceptance.

## Composition

Each Host process runs on a Tokio `LocalSet` in its own container/network
namespace with:

- the production `Net` swarm (`Net::new` / `Net::run`) with stock TCP and
  stock `libp2p-quic` listeners, stock libp2p SmartDial
  (`.with_smart_dial()`), Identify, connection limits, dual Kademlia and
  provider commands;
- the real Linux interface observer and multicast `DatagramTopic`
  (`InterfaceManager::watch_multicast`), with no injected interface events;
- production `InterfaceView`, `ConnectivityView` driven from Host
  connectivity, and `DiscoverySink` admitting one bounded single-peer
  candidate list and dialing through the production `DiscoveryDialer`;
- the compiled production `std/discovery` Cell, launched with the fixture P3
  executor against the production `discovery.interfaces` and
  `discovery.connectivity` extras;
- production `routing::AnnouncerImpl` / `FinderImpl` for provider
  registration and lookup over the Host LAN Kademlia;
- production `VatListenerImpl` (`serveAuthenticated`),
  `KeyMethodAuthorization` and `TerminalServer` guarding a small challenge
  `membrane.graft` service. Each Host authorizes only the other Host's
  identity public key (the key behind its PeerID). Unauthorized callers use a
  fresh key and receive `LoginStatus::Denied` without invoking the service.

The fixture also exposes narrow driver commands around the same production
objects: direct `DiscoverySink` submission, `RANDOM_PEER`, and `RETIRE`
(cancel the watcher generation and await its shutdown). These seams let the
identity and lifecycle scenarios choose an expected PeerID, control pending
cardinality and retire a generation deterministically; all candidate
admission and dialing still go through production `DiscoverySink`,
`DiscoveryDialer` and `Net::dial_discovered`.

The driver supplies the private topology. A hub container owns a bridge
`lan0` (multicast snooping disabled); every Host container has a veth pair
into the bridge and its own network namespace. Setup runs as root with
`NET_ADMIN` only in disposable `--network=none` containers; the Rust Host
runs as UID 65534. No physical Host interface or route is modified; the
driver only changes links, addresses and `tc` filters inside disposable
container namespaces. The driver never uses Docker networks or privileged
mode.

No `ipfs` executable or `IPFS_API` exists in the Host containers. `Net::new`
is called with `kubo_bootstrap = None` and no Kubo peers. This isolates the
Host discovery, provider DHT and authenticated service paths from Kubo; it
does not qualify Kubo mDNS, content retrieval, or stock CLI behavior when the
local Kubo API is missing.

## Scenarios

`--scenario` selects one of `tcp`, `quic`, `dual`, `silent`, `closed`,
`identity`, `lifecycle`, or `all` (default). Scenarios `tcp` through `closed`
use the production discovery Cell for cold discovery; `identity` and
`lifecycle` put the two Hosts on isolated multicast groups and drive
production `DiscoverySink` directly so the fixture can select wrong PeerIDs,
drop data traffic and fill the pending budget deterministically.

- **tcp**: only `/tcp/43144` listeners. Both Hosts advertise and submit
  TCP-only candidate lists. `tc` counters show TCP SYN/TCP packets and zero
  QUIC packets. The driver exercises partition, multicast socket closure,
  address replacement on B's same interface (`10.42.0.2` → `10.42.0.3`),
  link restoration, a fresh interface generation, reconnection over the new
  address, provider lookup after restoration and authorized calls in both
  directions. The partition uses a controlled `ss -K` teardown after the link
  is down so restoration does not wait for an OS TCP retransmission timeout.
- **quic**: only `/udp/43145/quic-v1` listeners. Both Hosts advertise and
  submit QUIC-only candidate lists; `tc` counters show QUIC packets and zero
  TCP packets.
- **dual**: both listeners and both suffixes. Each discovery submission
  carries `tcp,quic` in one candidate list; SmartDial ranks QUIC first with
  the native 30 ms private TCP stagger. The run records observed TCP socket
  evidence and QUIC traffic (the fixture does not claim they are exclusive).
  It also retires Host A's watcher generation after authenticated calls and
  verifies that established calls continue in both directions.
- **silent**: both Hosts listen dual and advertise both suffixes, while the
  driver installs a `tc` ingress `drop` action for QUIC `43145` on both
  Hosts. QUIC probes are transmitted (and counted) but silently lost; the
  native SmartDial TCP stagger establishes the authenticated connection.
- **closed**: Host A listens dual; Host B listens TCP only and the fixture
  adds an advertised `/ip4/0.0.0.0/udp/43145/quic-v1` suffix to its
  `NetworkState` with no corresponding listener. A's SmartDial tries the
  closed QUIC destination, gets immediate refusal, and falls back to TCP,
  while B's own healthy dial to A can use QUIC.
- **identity**: Hosts are on isolated multicast groups (`228.8.8.8:8822` and
  `228.8.8.9:8822`). Host A first submits a random wrong PeerID with B's
  real TCP+QUIC candidate list to production `DiscoverySink`: traffic reaches
  B, no connection is admitted, and the production unit tests assert the
  terminal `WrongPeerId` result on each transport and on an all-wrong combined
  list. The fixture records admission acknowledgement and observed traffic
  (in this run 6 QUIC packets plus 1 TCP SYN / 3 TCP packets at B), not the
  terminal dial error; SmartDial is first-success, so a wrong-peer completion
  can preempt another candidate, while the stock TCP stagger may still start
  and emit packets before the dial fails. Submitting the same list with B's
  correct PeerID then authenticates and authorized challenge calls succeed in
  both directions.
- **lifecycle**: Hosts are on isolated multicast groups and B's ingress drops
  TCP SYN, QUIC and all TCP to the service ports. Host A submits one real B
  peer plus three distinct random peers concurrently (four pending attempts),
  repeats the same nomination while one and while all four slots are full,
  and submits a fifth peer. The driver measures pending TCP sockets, fds and
  dropped traffic, then `RETIRE`s A's generation, submits a stale nomination,
  and releases B's drop filters. Pending sockets persist across retirement
  (stock Swarm cannot abort an in-flight handshake), then terminate on the
  released handshake path; A never reports authenticated connectivity and B's
  final connectivity event stays false. The fixture's late-denial evidence is
  indirect (no established connection or connected event); the loopback
  `discovery_rejects_late_admission_after_generation_retirement` test asserts
  the terminal `DialError::Denied` directly. `RETIRE` awaits watcher shutdown
  and fails on timeout rather than announcing success early.

Every cold-discovery scenario verifies: zero challenge service executions
before explicit invocation (discovery confers no authority); authorized
challenge calls succeed in both directions and echo the remote Host PeerID;
an unauthorized key is denied without changing the remote execution count;
and `FIND` locates the provider registered before first contact (and a
provider registered after contact in the opposite direction).

## Observed container evidence

Full selected output and all JSON measurements are in
[disconnected-lan-evidence.txt](disconnected-lan-evidence.txt). The run used
the Linux arm64 runtime image (`ww-quic-runtime:local`, Debian 13 with
`iproute2`), Rust 1.99.1, and production discovery component SHA-256
`866659c5afc88a589fff4ac175f4a23b07508f4eda41fa45a01f558a2fb8af13`. Values below are one run, in milliseconds, and are provisional.
`spawn → READY` is dominated by fixture P3/Wasmtime initialization, not Host
networking.

`contact_transports` is conservative: it reports TCP when an established TCP
socket is observed and otherwise infers QUIC from non-TCP traffic plus
authenticated connectivity. Linux `ss` reports QUIC sockets as unconnected UDP
sockets, and libp2p can hold connections on multiple transports at once (for
example A→B TCP and B→A QUIC in `closed`), so the table reports observed
TCP/QUIC traffic separately and the JSON retains raw socket lines.

| Scenario | spawn → READY | READY → contact (driver) | READY → contact (Host) | nominated | observed TCP A/B (SYN / packets) | observed QUIC packets A/B | contact evidence |
| --- | ---: | ---: | ---: | --- | --- | --- | --- |
| tcp | 635.8 | 16.7 | 17 | tcp | 1/16, 0/18 | 0/0 | tcp |
| quic | 633.3 | 65.0 | 65 | quic | 0/0, 0/0 | 28/28 | quic |
| dual | 640.9 | 66.0 | 67 | quic, tcp | 0/0, 0/0 | 29/28 | quic |
| silent | 669.1 | 76.9 | 77 | quic, tcp | 1/16, 1/37 | 3/3 | tcp |
| closed | 662.2 | 62.4 | 63 | quic, tcp | 0/5, 1/17 | 15/3 | tcp |
| identity | 666.6 | — | — | quic, tcp | wrong 1/3 at B; correct 0/0 at B | wrong 6, correct 15 | wrong no connection; correct QUIC |
| lifecycle | 673.6 | — | — | quic, tcp | 4 SYN-SENT pending | 2 + 10 dropped at B | pending then stale rejection |

In this run dual healthy reported QUIC as the established contact evidence
(no established TCP socket; 29/28 QUIC packets; observed TCP A/B 0/0, 0/0). Five
earlier isolated `--scenario dual` repeats also reported QUIC with READY →
contact 62–65 ms; one earlier full-suite run reported TCP evidence after the
stagger, so the preference is timing-sensitive under simultaneous
cross-dial: TCP starts after the stagger and whichever transport establishes
first wins. In `identity`, the wrong-peer submission took
44.6 ms and delivered 6 QUIC packets plus 1 TCP SYN / 3 TCP packets to B; no
connection or connected event appeared. The correct submission reached
authenticated contact in 49.5 ms with 15 QUIC packets and zero TCP
SYN/established sockets, and both authorized calls succeeded (challenge counts
1/1). The fixture's identity evidence is admission/connection observation, not
a terminal dial-error record; the loopback unit tests assert terminal
`WrongPeerId` for each transport and for an all-wrong combined list. In
`dual`, retiring A's watcher at Host elapsed 271 ms preserved established
calls in both directions (driver 2.0/1.4 ms; challenge counts 2/2).

Other timing and provider measurements from the same run:

| Measurement | tcp | quic | dual | silent | closed |
| --- | ---: | ---: | ---: | ---: | ---: |
| provider `PROVIDE` before contact (driver) | 0.9 | 1.0 | 0.7 | 0.8 | 0.9 |
| provider `FIND` before-contact key (driver) | 1.3 | 1.8 | 1.7 | 1.6 | 1.8 |
| provider `PROVIDE` after contact (driver) | 0.5 | 0.6 | 0.6 | 0.5 | 0.6 |
| provider `FIND` after-contact key (driver) | 2.0 | 2.7 | 2.6 | 2.2 | 2.3 |
| authorized call A→B / B→A (driver) | 2.3 / 1.4 | 2.6 / 1.9 | 2.3 / 1.9 | 2.4 / 1.9 | 2.4 / 2.8 |
| unauthorized call denied (driver) | 1.5 | 1.1 | 1.3 | 1.6 | 1.9 |
| partition restore → connected (driver) | 135.8 | — | — | — | — |
| provider `FIND` after restore (driver) | 4.8 | — | — | — | — |
| calls after restore A→B / B→A (driver) | 4.0 / 5.4 | — | — | — | — |

### Lifecycle, pending sockets and resources

The lifecycle run recorded baseline Host A 29 fds / 132.7 MiB RSS / 25
threads. After one real-peer submission and a repeated nomination:
- first submission driver 41.4 ms; at 297 ms one TCP SYN-SENT socket and one
  dropped SYN + 2 dropped QUIC packets were observed at B;
- repeating the same nomination while one slot was occupied returned
  `error:Failed` in 1.1 ms and left the socket count unchanged;
- concurrent fan-out of three additional peers took 5.4 ms overall and all
  three submissions returned `ok`;
- repeating the nomination with all four slots occupied and submitting a
  fifth distinct peer both returned `error:Overloaded` (driver 0.7 ms and
  0.5 ms respectively);
- at 1101 ms four TCP SYN-SENT sockets were present with A at 33 fds,
  133.7 MiB RSS and 25 threads; the same four sockets persisted at 1686 ms;
- retiring A's generation took 3.3 ms; the stale submission returned
  `error:Failed` in 0.8 ms while four SYN-SENT sockets still remained at
  1780 ms;
- releasing B's ingress filters cleared the pending sockets after 1412 ms
  (total first-submit-to-terminal lifetime 3192 ms), with A and B still
  reporting `EVENT CONNECTED value=false`, no established sockets, and A
  finishing at 26 fds / 133.8 MiB RSS / 25 threads (the watcher and multicast
  socket were closed by retirement).

The fixture's late-denial evidence is indirect (no established connection or
connected event; final B disconnected); the loopback
`discovery_rejects_late_admission_after_generation_retirement` test asserts
`DialError::Denied` directly. The lifecycle entries use two candidates per
submission (one TCP and one QUIC); the theoretical worst case of four
eight-TCP-candidate submissions (32 TCP dial futures/sockets) is not exercised
by this two-candidate case.

The final RSS/fds/threads per Host were:
tcp 131.8/131.0 MiB, 27/27 fds; quic 132.2/131.1 MiB, 27/27 fds; dual 132.0/131.4 MiB, 26/29 fds; silent 131.1/131.5 MiB, 31/31 fds; closed 131.9/131.6 MiB, 30/28 fds; identity 130.0/129.4 MiB, 29/29 fds; lifecycle 133.8/132.8 MiB, 26/29 fds. All Hosts
ran 25 threads. The peak lifecycle pending state added four fds and about
1 MiB RSS at A; the stock QUIC dialer endpoint socket present at baseline was
reused across the four pending attempts (no new per-attempt UDP socket).

The TCP partition run produced a new interface generation on B, a B
established socket with local address `10.42.0.3:43144`, a provider lookup
returning B's new `/ip4/10.42.0.3/tcp/43144` address, and successful
authorized calls in both directions after restoration. Challenge execution
counts were zero before invocation, one after the first authorized call in
each direction, still one after the unauthorized denial, and two in each Host
after restoration (and after dual's retirement calls).

## Limits and remaining acceptance

- **Container evidence only.** This does not satisfy the physical two-machine
  disconnected-LAN requirements of #1050 (physical LAN, hardware, real
  network stacks, cold FHS/CLI conditions). It provides container-level
  milestone, traffic and resource evidence only.
- **No stock activation in this fixture.** The fixture launches the compiled
  production discovery Cell directly through the P3 fixture executor and
  supplies the production `Interfaces`/`Connectivity` servers. Stock FHS
  inclusion, `--discover`/`WW_DISCOVER`/default resolution, Host/PID0 delivery
  and explicit opt-out are qualified separately through the production
  activation and `tests/discovery_delivery.rs` tests; this fixture remains
  transport/scenario container evidence. Separate stock activation
  packet-counter evidence (real Linux Host, staged stock FHS, tc UDP/8822
  egress/ingress counters for default activation, CLI/environment opt-out,
  whiteout masking and withdrawal) is recorded in
  [discovery-activation-evidence.txt](discovery-activation-evidence.txt) from
  [`tests/discovery_activation_linux.py`](../../discovery_activation_linux.py).
  OrbStack virtual LAN evidence with two stock Hosts, separate pinned Kubo
  0.33.0 instances, owner-session provider lookup, authenticated calls, denial,
  opt-out and link recovery is in [stock-lan.md](stock-lan.md) and
  [stock-lan-evidence.txt](stock-lan-evidence.txt); it is virtual LAN evidence
  only and separate from physical #1050 acceptance.
- **Fixture seams in new scenarios.** `closed` injects an advertised suffix
  into `NetworkState` without binding a listener to exercise immediate
  failure. `identity` and `lifecycle` use direct production `DiscoverySink`
  submissions on isolated multicast groups rather than Cell nominations, so
  wrong PeerIDs, drop filters and pending cardinality are controlled; the
  production Cell still runs on those groups.
- **No Kubo or content conditions.** Provider discovery uses Host LAN
  Kademlia, not Kubo mDNS or Kubo content routing. Missing content,
  unavailable local Kubo API versus loss of internet, and stock installation
  checks remain untested here.
- **Scope of topology.** One interface per Host and one LAN segment.
  Ordinary OS routing is accepted for R3; strict outbound interface
  confinement is withdrawn as an R3 requirement, and discovery on one
  interface does not guarantee unicast connection establishment through that
  interface. Multihomed/VPN, overlapping networks, bridge loss with multiple
  segments, five newcomers, two-group merge, storms and peak offered load are
  not covered by this two-Host fixture. Concurrent fan-out is four pending
  single-peer submissions from one Host to one on-link target, not an
  N-peer mesh.
- **Socket/transport observation.** Pending and established TCP sockets are
  read from Linux `ss`; QUIC sockets are unconnected UDP and per-attempt QUIC
  state is not exposed by `ss`. `identity`/`lifecycle` run on isolated
  multicast groups and are not simultaneous with Cell discovery. The
  four-submission pending budget bounds `ConnectionId`s, not transport
  sockets: with up to eight candidates per submission the worst case is 32
  TCP dial futures across four full submissions; this fixture's lifecycle
  case uses two candidates per submission and does not exercise that worst
  case.
- **Single-run timings.** Values are not p95/percentiles and include fixture
  runtime overhead. They establish the measurement plumbing and provisional
  baselines, not production budgets. Dual healthy selection varied between
  QUIC (5/5 isolated repeats, 62–65 ms) and TCP in one full-suite run.
- **Service scope.** The authorized challenge is a fixture capability served
  by production `VatListenerImpl`/Terminal policy, not a packaged application
  Cell or full FHS grant deployment. Provider records in this namespace
  include loopback aliases from libp2p's wildcard-listener expansion alongside
  the LAN address.

## Reproduce

Run from a checkout with submodules initialized and the pinned P3 toolchain
configured (see the repository Makefile). Build the `fanout` test binary as
a Linux binary and use a runtime image with `iproute2`; the Host binary must
match the container architecture and glibc.

```bash
set -euo pipefail
make discovery-cell
binary=$(
  cargo test --locked --manifest-path tests/fixtures/topic/host/Cargo.toml \
    --test fanout --no-run --message-format=json |
    jq -er 'select(.reason == "compiler-artifact" and .target.name == "fanout" and .profile.test and .executable) | .executable'
)
python3 -u tests/fixtures/topic/disconnected_lan_linux.py \
  "$binary" "$PWD/std/discovery/bin/discovery.wasm" ww-quic-runtime:local \
  --scenario all
```

The driver accepts `--scenario tcp|quic|dual|silent|closed|identity|lifecycle|all`
and exits nonzero on any unexpected outcome or timeout. It removes all
disposable containers on exit.

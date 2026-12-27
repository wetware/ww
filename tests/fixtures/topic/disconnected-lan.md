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
  stock `libp2p-quic` listeners, Identify, connection limits, dual Kademlia
  and provider commands;
- the real Linux interface observer and multicast `DatagramTopic`
  (`InterfaceManager::watch_multicast`), with no injected interface events;
- production `InterfaceView`, `ConnectivityView` driven from Host
  connectivity, and `DiscoverySink` dialing through the production
  `DiscoveryDialer`;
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

The driver supplies the private topology. A hub container owns a bridge
`lan0` (multicast snooping disabled); every Host container has a veth pair
into the bridge and its own network namespace. Setup runs as root with
`NET_ADMIN` only in disposable `--network=none` containers; the Rust Host
runs as UID 65534. No physical Host interface or route is modified; the
driver only changes links and addresses inside disposable container
namespaces, including the TCP scenario's partition and address replacement.
The driver never uses Docker networks or privileged mode.

No `ipfs` executable or `IPFS_API` exists in the Host containers. `Net::new`
is called with `kubo_bootstrap = None` and no Kubo peers. This isolates the
Host discovery, provider DHT and authenticated service paths from Kubo; it
does not qualify Kubo mDNS, content retrieval, or stock CLI behavior when the
local Kubo API is missing.

## Scenarios

`--scenario tcp`, `quic`, `dual` (default `all`) configure the Host listeners
and advertised transport suffixes:

- **tcp**: only `/tcp/43144` listeners. Both Hosts advertise TCP only and
  authenticate over scoped TCP. `tc` counters record TCP SYN/TCP packets and
  zero QUIC packets.
- **quic**: only `/udp/43145/quic-v1` listeners. Both Hosts advertise QUIC
  only and authenticate over stock QUIC. `tc` counters record QUIC packets
  and zero TCP packets.
- **dual**: both listeners and both suffixes. The driver records which
  transports were nominated and which actually carried the authenticated
  connection.

Every scenario runs cold discovery with Host B starting first and registering
a provider key **before Host A exists**, then starting Host A and waiting for
authenticated compatible connectivity in both Hosts. It then verifies:

1. the challenge service has executed zero times before explicit invocation
   (discovery confers no authority);
2. authorized challenge calls succeed in both directions and echo the remote
   Host PeerID; an unauthorized key is denied and does not change the remote
   execution count;
3. `FIND` locates the provider registered before first contact, including its
   peer ID and advertised addresses; a provider registered after contact is
   found in the opposite direction;
4. in the TCP scenario only: link-down partition, multicast socket closure,
   address replacement on B's same interface (`10.42.0.2` → `10.42.0.3`),
   link restoration, a fresh interface generation, reconnection over the new
   address, provider lookup after restoration, and authorized calls in both
   directions after restoration.

The TCP partition uses a controlled `ss -K` socket teardown after the link is
down so restoration does not wait for an OS TCP retransmission timeout. The
driver verifies established sockets are gone while the link is down and that
the restored connection uses B's new local address. The Host process is not
restarted, so its provider registration and identity persist across the
partition.

## Observed container evidence

Full selected output and measurements are in
[disconnected-lan-evidence.txt](disconnected-lan-evidence.txt). The run used
the Linux arm64 runtime image (Debian 13 with `iproute2`), Rust 1.99.1, and
production discovery component SHA-256
`db53f80807fd4c4dd09f700e601c0f8a8c57a644c7302c735a0ae8a7f1d16a03`.
Values below are one run, in milliseconds, and are provisional. The
`spawn → READY` column is dominated by fixture P3/Wasmtime initialization, not
Host networking. Driver command durations run over the already-established
authenticated connection.

| Scenario | spawn → READY | READY → authenticated contact | spawn → contact | contact transport | nominated transports |
| --- | ---: | ---: | ---: | --- | --- |
| tcp | 636.2 | 24 | 659.6 | tcp | tcp |
| quic | 629.0 | 66 | 695.0 | quic | quic |
| dual | 625.0 | 8 | 632.9 | tcp | quic, tcp |

Other milestone and operation timings from the same run:

| Measurement | tcp | quic | dual |
| --- | ---: | ---: | ---: |
| provider `PROVIDE` before contact (driver) | 0.8 | 0.7 | 0.9 |
| provider `FIND` before-contact key (driver) | 1.4 | 1.6 | 1.6 |
| provider `PROVIDE` after contact (driver) | 0.6 | 0.6 | 0.6 |
| provider `FIND` after-contact key (driver) | 1.7 | 1.9 | 1.7 |
| authorized call A→B / B→A (driver) | 2.6 / 1.5 | 2.8 / 1.6 | 2.8 / 1.7 |
| unauthorized call denied (driver) | 1.7 | 1.5 | 1.7 |
| partition restore → connected (driver) | 120.8 | — | — |
| provider `FIND` after restore (driver) | 2.4 | — | — |
| calls after restore A→B / B→A (driver) | 2.1 / 2.0 | — | — |

Traffic and resource observations at contact/finish (Host ingress `tc`
counters, unless noted; candidate counts are `DiscoverySink` boundary
submissions observed by the fixture wrapper around production admission):

| Scenario | multicast rx/tx packets A/B at contact | TCP SYN packets A/B at contact | QUIC packets A/B at contact | candidates attempted/failed A/B | final RSS (MiB) A/B | threads / fds |
| --- | --- | --- | --- | --- | --- | --- |
| tcp | 5/1, 1/5 | 1/0 | 0/0 | 2/1, 2/1 | 129.9 / 131.6 | 25 / 28 |
| quic | 5/1, 1/5 | 0/0 | 28/29 | 1/0, 1/0 | 131.4 / 132.0 | 25 / 27 |
| dual | 4/1, 1/5 | 1/0 | 0/0 | 2/2, 2/1 | 133.3 / 132.4 | 25 / 30 |

The TCP partition run produced a new interface generation on B, a B
established socket with local address `10.42.0.3:43144`, a provider lookup
returning B's new `/ip4/10.42.0.3/tcp/43144` address, and successful
authorized calls in both directions after restoration. Challenge execution
counts were zero before invocation, one after the first authorized call in
each direction, still one after the unauthorized denial, and two in each Host
after restoration.

### Dual-transport observation

In the dual scenario both TCP and QUIC suffixes were advertised and nominated
(`transports_seen = [quic, tcp]`), but only TCP carried packets and reached
authenticated contact (`contact_transports = [tcp]`; QUIC packets `0`). The
QUIC nomination returned `Failed` in the same submission interval as the
successful TCP nomination; no QUIC packets were observed. This records
current production behavior: the
ratified R3 preference to use QUIC v1 first with TCP as fallback is not
implemented or demonstrated by this fixture. It remains a qualification gap
for the discovery/transport slice; this harness does not change production
selection.

## Limits and remaining acceptance

- **Container evidence only.** This does not satisfy the physical two-machine
  disconnected-LAN requirements of #1050 (physical LAN, hardware, real
  network stacks, cold FHS/CLI conditions). It provides container-level
  milestone, traffic and resource evidence only.
- **No stock activation.** The fixture launches the compiled production
  discovery Cell directly through the P3 fixture executor and supplies the
  production `Interfaces`/`Connectivity` servers. Optional staging and PID0
  `WW_DISCOVER` default/`off` resolution are implemented outside this fixture
  but not exercised here; stock FHS inclusion of `/boot/discovery.wasm`,
  `--discover` CLI resolution, root/PID0 capability delivery and default
  activation remain separate work.
- **No Kubo or content conditions.** Provider discovery uses Host LAN
  Kademlia, not Kubo mDNS or Kubo content routing. Missing content,
  unavailable local Kubo API versus loss of internet, and stock installation
  checks remain untested here.
- **Scope of topology.** One interface per Host and one LAN segment. Strict
  interface-scoped QUIC is deferred to #1338; multihomed/VPN, overlapping
  networks, bridge loss with multiple segments, five newcomers, two-group
  merge, storms and peak offered load are not covered by this two-Host
  fixture.
- **Single-run timings.** Values are not p95/percentiles and include fixture
  runtime overhead. They establish the measurement plumbing and provisional
  baselines, not production budgets.
- **Service scope.** The authorized challenge is a fixture capability served
  by production `VatListenerImpl`/Terminal policy, not a packaged application
  Cell or full FHS grant deployment. Provider records in this namespace
  include loopback aliases from libp2p's wildcard-listener expansion alongside
  the LAN address.

## Reproduce

Run from a checkout with submodules initialized and the pinned P3 toolchain
configured (see the repository Makefile). On Linux, build the `fanout` test
binary and a runtime image with `iproute2`; the Host binary must match the
container architecture and glibc.

```bash
set -euo pipefail
make discovery-cell
binary=$(
  cargo test --locked --manifest-path tests/fixtures/topic/host/Cargo.toml \
    --test fanout --no-run --message-format=json |
    jq -er 'select(.reason == "compiler-artifact" and .target.name == "fanout" and .profile.test and .executable) | .executable'
)
image=$(docker build -q - <<'DOCKERFILE'
FROM debian:13-slim
RUN apt-get update && apt-get install -y --no-install-recommends iproute2
DOCKERFILE
)
python3 -u tests/fixtures/topic/disconnected_lan_linux.py \
  "$binary" "$PWD/std/discovery/bin/discovery.wasm" "$image"
```

The driver accepts `--scenario tcp|quic|dual|all` and exits nonzero on any
unexpected outcome or timeout. It removes all disposable containers on exit.

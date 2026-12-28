# Observing IPv4 interface generations

The opt-in [Host driver](../src/host/interfaces/watch.rs) feeds
[`InterfaceManager`](capabilities.md#interface-generations) on its LocalSet.
It owns observation for one epoch. The caller supplies the per-generation
owner future. When the effective kernel root selects `/boot/discovery.wasm`
and the resolved `DiscoveryEndpoint` configuration (explicit `--discover`,
then `WW_DISCOVER`, then the default) is not `off`, the production Host starts
one driver for each kernel generation through `HostDiscovery`. Absent effective
components, whiteout removal and opt-out start no observer or multicast
membership; the stock FHS includes the component by default.

Subscribe before enumeration. Read notifications during enumeration and
drain the socket before accepting the result. A conflicting notification
invalidates a scan even when the final address is identical. Known link or
address discontinuities cancel affected owners immediately. An address
change can make another link's local address ambiguous.

A complete scan reconciles assignments. A periodic scan checks for drift
without replacing healthy generations. The provisional interval is five
seconds. Retry after 100 ms for a concurrent change, an interrupted dump or
an owner exit. An unusable snapshot or lost continuity retires uncertain
owners. A fatal observer error ends this run after joining owners. The
caller can start a new manager after cleanup. Keep driving `watch` after
cancelling its shutdown token until it returns.

The manager limits assignments and owners separately. The observer also
uses the assignment limit for link records. Read at most 64 datagrams per
batch before yielding. The driver queues no unbounded event history.
There is no maximum generation age. No observer can retract traffic already
sent between an OS change and its notification. Established connections
remain independent of discovery.

## Delegating observed interfaces

On Linux and macOS, the Host can run
[`InterfaceManager::watch_multicast`](../src/host/interfaces/grants.rs)
with an `InterfaceView`, `NetworkState`, a fixed group, Datagram limits
and a native sink factory. When the effective root contains
`/boot/discovery.wasm` and the resolved discovery configuration is not `off`,
the production Host uses this path per kernel generation through
`HostDiscovery`, which exports the view through root `Membrane` extras; PID0
forwards it to one discovery Cell. Effective absence, whiteout removal,
`--discover off` or `WW_DISCOVER=off` disables the path. The stock FHS includes
that component. Use the same epoch channel for the manager and view.
Supply a view with space for all admitted owners. Keep the view across
observer restarts in that epoch.

The Host supplies a sink scoped to the selected generation. The factory
must return promptly. The sink owns candidate admission policy and budgets.
The driver publishes the two grants only after the multicast sockets open.
A setup error leaves that generation unpublished. The observer rescans
after worker exit. A fatal observer error returns to the caller after
shutdown. To recover, run a new manager with the existing view.

`InterfaceGrants::serve_host` connects one dedicated Datagram owner per
live manager slot to the view and derives `listenSuffixes` from the actual
bound Host listeners in `NetworkState`. Listener add/remove events refresh
only metadata for the same generation. A known discontinuity cancels the
affected Topic and withdraws its grant pair synchronously. The Cell may
skip an empty intermediate snapshot. A new generation always gets a fresh
key.
The worker still occupies its slot until the socket and delivery tasks
join. Keep polling the driver through shutdown. Dropping its future only
requests cleanup. Caller-held snapshots and runtime buffers are outside
the owner limit. No generation owns established connections.

## Linux

The [Linux observer](../src/host/interfaces/watch/linux.rs) subscribes to
`RTMGRP_LINK` and `RTMGRP_IPV4_IFADDR` on a nonblocking `NETLINK_ROUTE`
socket. A second socket requests link and IPv4 address dumps. Each has
a 64 KiB user-space receive buffer. Discard interrupted dumps and rescan.
Treat `ENOBUFS`, truncation and invalid notification framing as continuity
loss. Require indexed, up, running multicast links. Exclude loopback,
point-to-point and tentative, deprecated or failed addresses. Use
`IFA_LOCAL` for the local address. Include ineligible assignments in the
duplicate check.

Fast CI runs the unprivileged Host tests. To exercise lifecycle mutations
on GNU/Linux, use Docker, Python 3 and jq. Build the binary for the image's
architecture and libc. Only the disposable container gets `NET_ADMIN`.
The observer runs as UID 65534 without capabilities. The driver creates
dummy links inside an isolated namespace and never edits Host links.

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
python3 -u tests/interface_observer_linux.py "$binary" "$image"
```

The [driver](../tests/interface_observer_linux.py) inserts changes between
enumeration and commit, overflows a deliberately small receive buffer and
checks retirement of both owners. It then runs the live observer through
identical replacement, address replacement and index reuse. The unaffected
owner stays live. A duplicate local address blocks the ambiguous source
until removal. Cancellation joins all owners and restores the initial
descriptor count.

## macOS

The [Darwin observer](../src/host/interfaces/watch/darwin.rs) opens one
nonblocking `PF_SYSTEM / SYSPROTO_EVENT` socket. It requests a 128 KiB
receive buffer and reads into 8 KiB. It enumerates IPv4 assignments and
link indices together with `getifaddrs`. The limits apply to records
retained by the observer. The synchronous OS call can allocate a larger
temporary result and must return before shutdown completes.

Darwin assigns event IDs before applying socket filters. A gap on a
link-only socket can represent another event class. Subscribe without a
filter restriction and track IDs before decoding Apple network events.
Discard unrelated payloads. Ignore multicast membership changes. Use the
last accepted name-to-index mapping at detach because a live lookup may
already fail. An IPv4 deletion invalidates the selected source even if the
next enumeration reports the same address.

Sample `SIOCGKEVID` after subscription and after draining to `WouldBlock`,
including on periodic scans. This detects a missing tail even on an idle
socket. Track at most 64 out-of-order IDs across 32-bit wraparound. If an
ID is missing, withhold new assignments and drain again. Existing owners
survive if the hole closes before confirmation. If the same hole persists
after 100 ms, continuity is uncertain. Retire all owners and enumerate
again. Exhausting reorder storage also retires all owners. Neither signal
identifies the missing event's class.

Run the deterministic tests and the optional passive comparison as an
ordinary macOS user.

```bash
cargo test --locked -p ww --lib host::interfaces::
cargo test --locked -p ww --lib host::interfaces::watch::darwin::tests::passive -- --ignored --nocapture
```

The comparison stalls a second reader with a 1 KiB receive buffer for
130 seconds. It requires enough ambient events to overflow that buffer.
It reports aggregate counts only. No test changes macOS network settings.
The deterministic tests inject Darwin records for startup conflicts,
identical replacement, detach, index reuse, filtering, delay and loss.
These tests do not establish completeness on physical links.

## Ordinary Cell qualification

The [P3 tests](../tests/fixtures/topic/host/datagram/tests/interfaces/observed.rs)
run through the fixture PID0 and the production snapshot server. The
default test injects assignments, a stale startup scan, address replacement,
link removal, notification loss and observer failure. It checks continued
delivery and recorded nominations on an unaffected link. It restarts the
manager with the same view and verifies cancellation and joined shutdown.
With the Cell at revision 10, the test replaces the manager 128 times on
the same binding. Each withdrawal and publication advances the revision.
Retired observer events, scan results and cleanup calls must leave the
successor intact. The Cell resumes at revision 266 and subscribes once.
The test checks release of the native sink before yielding and release of
the fixture scope after joining. These checks do not measure transport
buffers or allocator reclamation. The two-owner test limit is provisional.

Build the [fixture](../tests/fixtures/topic/README.md) with the P3 toolchain.
On Linux, use the isolated image from the Linux instructions above.

```bash
make -f Makefile -f tests/fixtures/topic/probe.mk topic-probe
export TOPIC_WASM="$PWD/target/wasip3/wasm32-wasip3/release/topic_probe.wasm"
manifest=tests/fixtures/topic/host/Cargo.toml
cargo test --locked --manifest-path "$manifest" --test fanout interfaces:: -- --test-threads=1
```

The Linux probe subscribes through the live driver and opens real multicast
sockets. The driver creates a dummy interface, replaces its address, removes
the link and reuses the index. The test checks the Cell's subscription
counts and rejection of retained grants. No packet exchange is required.

```bash
fanout=$(
  cargo test --locked --manifest-path "$manifest" --test fanout --no-run --message-format=json |
    jq -er 'select(.reason == "compiler-artifact" and .target.name == "fanout" and .executable) | .executable'
)
python3 -u tests/interface_observer_linux.py "$fanout" "$image" --topic-wasm "$TOPIC_WASM"
```

On macOS, the passive test requires a stable eligible IPv4 address. It uses
the live observer with an in-memory Datagram owner. It neither joins groups
nor changes network configuration.

```bash
cargo test --locked --manifest-path "$manifest" --test fanout interfaces::observed::passive -- --ignored
```

## Qualification limits

Neither observer detects a network change that produces no observed
discontinuity and leaves the same assignments. Wi-Fi roaming, suspend and
resume ordering, controlled macOS link changes and overlapping physical
macOS networks still require qualification. No platform-specific Wi-Fi or
power observer runs here. Reconciliation imposes no generation lifetime.

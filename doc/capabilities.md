# Capabilities

Wetware has no ambient node authority. This document covers the capability
model an agent receives at birth,
the membrane mechanism that enforces attenuation, and the three
configuration surfaces that determine what the agent can do.

For the host-side architecture (cell layout, deployment lifecycle, layer
resolution), see [architecture.md](architecture.md).

## Content as capability

An image-backed cell's read-only filesystem is a `CidTree` rooted at its
image. A CID names content; when known-CID CAS wiring is present, that name is
a copyable bearer locator for readable content, not a confidential or
unforgeable authority reference. It can be shared and can have node resource
effects. The host does not give an ordinary child a general IPFS control
capability merely by making that read path available.

This makes WASI preopens a protocol detail, not a security boundary.
The host preopens `CidTree::staging_dir()` at `/` so the guest's WASI
implementation has a descriptor to anchor lookups against, but the
content the guest sees behind that descriptor is scoped by `CidTree`'s
root, not by the preopen.

## One enforcement substrate, three configuration surfaces

There is exactly one enforcement mechanism for capability policy that
must survive a boundary crossing: the hook-level membrane
(`crates/membrane`), which filters calls by `(interfaceId, ordinal)`
on the capability reference itself and recursively wraps capabilities
found in results and pipelines. `CallGuard`s compose lifecycle decisions
such as epoch expiry and targeted revocation with that method policy.
Everything else is configuration — three surfaces that decide *which
references exist where*:

| Surface | What it controls | How to change it |
|---------|------------------|------------------|
| **Child Membrane** | Which typed RPC capability references enter an ordinary child | Supply a narrow `Membrane` to `Executor.spawn` or listener registration; respawn |
| **Terminal authority policy** | Which verified login identity receives which method profile over one application capability | Publish with `VatListener.serveAuthenticated`; the listener creates one `Terminal` per stream |
| **Image root / CAS wiring** | The fixed read-only root and optional known-CID reads | Select the execution context; respawn |

Trusted PID0 receives a broad root `Membrane`. Each ordinary child receives
only the `Membrane` reference supplied by its parent. The root Atom binding flows
through `ww::stem::atom::Source`. When the Atom value changes, the host first
broadcasts an authoritative epoch whose `root` is `None`. That broadcast
invalidates the old generation's capabilities and causes PID0 teardown before
filesystem preparation. The host composes the new head with the frozen boot overlays,
gates activation on the head and effective-root pins, pre-warms and swaps
`CidTree`, then broadcasts `root: Some(effective)`. The generation loop starts
PID0 only from the rooted broadcast. `WW_ROOT` identifies the guest-visible
effective `CidTree` root for that generation. Explicit `/ipfs/<cid>/...` paths
remain literal content-addressed paths. The process-local graft and readiness
gate use the same captured epoch sequence, so a PID0 generation cannot
activate with a root from one epoch and
authority from another epoch.

## Hook-level attenuation

`crates/membrane` wraps a Cap'n Proto client hook with a `Policy`. The wrapped
capability enforces its method allowlist at the capability reference. The
policy therefore crosses process and vat boundaries with the reference. A
caller cannot bypass the policy by casting the reference to another typed
client.

- Rust integrations can construct an `Allowlist` directly or use
  `MethodProfile::allow_method` with generated request methods.
- Re-attenuation with static allowlists intersects the allowed method keys and
  collapses the result into one membrane layer.
- Capabilities returned by allowed methods are wrapped in the same membrane.
  The policy therefore confines the reachable capability graph.
- The schema resolver cannot build an allowlist for a capability without
  associated compiled schema metadata. That case requires the deferred
  schema-association design.
- Trusted configuration can construct a policy-bound `Terminal` from compiled
  `(interfaceId, ordinal)` coordinates. Typed capture avoids accidental
  ordinal mistakes; it is not a security boundary against malicious deployer
  code.

## Topic capability contract

[`topic.capnp`](../capnp/topic.capnp) defines the shared RPC contract.
[`rpc::topic::InMemoryTopic`](../crates/rpc/src/topic.rs) implements
`Topic(Payload)` on a Tokio `LocalSet`. Stock PID0 grants no Topic. A trusted
provisioner must delegate a preconfigured capability to a Cell. The reference
determines authority. `Topic.name()` returns an immutable description. Two
topics can share a name and a receive type while remaining independently
revocable.

`Topic(T)` inherits `Publisher` and `Subscriber(T)`. A provisioner can grant
`publish` and `subscribe` independently. Capture each method on its declaring
interface. All instantiations of a generic interface share method keys.
Enforce separate grants on separate references, even when the receive types
differ. Casting a client changes the Rust type and preserves the grant.

Allow `Subscription.cancel` and `Subscription.wait` through the recursive
policy on a subscribe grant so both pipelined and resolved handles work.
Each handle exposes only these operations on its own registration, even
when the parent grant permits publication. The subscriber separately
supplies a callback restricted to `Consumer.consume`.

### Datagram delivery

[`discovery.capnp`](../capnp/discovery.capnp) defines the receive type for
`Topic(Datagram)`. A publisher supplies only bytes. The Host supplies the
observed UDP source and payload to each consumer. `SocketAddress.ipv4`
stores the first octet in the high byte. For example, `192.0.2.22` encodes
as `0xc0000216`. The `ipv6` arm requires exactly 16 network-order
octets. Use `SocketAddress`'s Rust reader method `ip()` to validate the
union tag and length. Use `require_ipv4()` at IPv4-only boundaries. The
current Datagram adapter and recording sink support only IPv4. Interface
scope comes from the grant, including for future link-local IPv6 use.
An address carries no zone identifier.

IPv4 retains its original field ordinals and uses union tag zero in the
old padding. Older readers ignore the tag and can mistake IPv6 for IPv4.
Only send IPv6 to readers known to support the union. Unchanged type IDs
do not establish support. Rebuild Rust callers that used `get_ipv4()`.

[`rpc::topic::datagram::DatagramTopic`](../crates/rpc/src/topic/datagram.rs)
runs on a Tokio `LocalSet`. A trusted owner fixes the destination and
issues publish-only, subscribe-only or combined grants. Only the Host
holds a `DatagramPort`. The Host must validate the interface, source,
destination and truncation before calling `observe`.

| Path | Admission and delivery |
| --- | --- |
| Host to Cell | A private `InMemoryTopic` publisher admits one frame per observation. Each registration charges six source bytes plus the payload. Overload evicts the oldest queued frames. |
| Cell to Host | `publish` admits raw bytes to one FIFO shared by the scope's publishers. Reject excess bytes or messages without evicting accepted publications. The Host drains the FIFO with `recv` or `try_recv`. |

`DatagramLimits` sets the raw payload limit in both directions. Each
direction has its own fixed one-second admission window across all grants.
A one-second interval crossing a boundary can admit twice the configured
rate. A full outbox rejects calls before charging the rate. Empty
publications still consume a slot. The adapter opens no sockets.

Grant revocation ends that grant's subscriptions and rejects new calls.
Accepted egress belongs to the scope. Owner release stops admission and
requests cancellation. A tracked task discards pending egress on epoch
retirement or executor shutdown and wakes waiting readers. Await
`DatagramTopic::shutdown` to join that task and the delivery workers.
The limits cover application queues and registrations. A dequeued
publication belongs to the Host. RPC, allocator and Wasm memory are
outside these limits.

A separate `CandidateSink` grant accepts a binary PeerID and a bounded
nonempty list of proposed TCP or QUIC v1 destinations without requiring a
previous datagram. `Transport` defines `tcp @0` and `quicV1 @1`;
`Candidate` carries `transport :Transport` and `destination :SocketAddress`;
`submit` carries `peerId :Data, candidates :List(Candidate)` with at most
eight entries. An unset transport enum field reads as `tcp`; unknown
transport ordinals fail with `Failed` and never select `tcp`.
`CandidateSink` uses the fresh interface ID
`0xfefa1b3e2056ea3b` and `Candidate` type ID `0xf1a4f4ed2b45afb4`; the
pre-transport ID `0x903644046d2ae01c` and single-transport ID
`0xb95ccb7e0f6ca6f5` are retired. The sink fixes the interface generation.
Acknowledgement means local admission only. A nomination establishes no
authenticated identity, membership or execution authority. The
[fixture](../tests/fixtures/topic/datagram.md) supplies a recording sink.
The production Host `DiscoverySink` validates every candidate and passes the
deduplicated address list to one stock libp2p SmartDial dial; SmartDial ranks
QUIC first with native staggered TCP fallback. Both discovery and ordinary
dials use OS routing and do not pin the outbound interface; that ordinary
routing behavior is accepted for R3, and strict outbound interface
confinement is withdrawn as an R3 requirement (see
[discovery transport](discovery-transport.md)). The custom scoped TCP
transport has been removed.

Alpha has no deployed `CandidateSink` consumers. The list contract is not
wire-compatible with either earlier layout: a pre-transport sink has no
transport field, and a single-transport sink expects `destination` where the
candidate list pointer appears. Fresh interface and type IDs keep
cross-version calls from reaching admission or reinterpreting fields; no
compatibility methods, legacy adapters, version negotiation or V2 naming are
provided. Calls using a retired ID fail at dispatch with `Unimplemented`, or
with `PermissionDenied` when a current method-profile membrane permits only
the new method key. Calls using the current ID fail the same way against
either earlier sink. The authority tests pin both client-call and
server-side rejections and the Candidate/CandidateSink IDs.

On Linux and macOS, the Host can explicitly open a
[`MulticastTopic`](../src/host/multicast.rs) for one IPv4 interface generation.
It owns the adapter, two interface-bound sockets and one tracked local I/O
task. The sender fixes the group, port and TTL 1. The receiver verifies
packet metadata and admits only eligible sources on the selected link.
The caller must retire the generation on interface or address replacement.
See [qualification and lifecycle](../tests/fixtures/topic/multicast.md).
Stock PID0 does not open a membership.

### Interface generations

[`InterfaceManager`](../src/host/interfaces.rs) accepts injected observations
on one executor `LocalSet`. The [platform observer](interface-observation.md)
can drive it explicitly. When stock discovery is enabled and the effective
component is present without opt-out, the production Host drives this manager
for each kernel generation.
Run one manager at a time per epoch. Keep the `Observer` handle for the lifetime of
the subscription. Subscribe before starting a scan. Drain pending changes
before submitting a complete snapshot. A concurrent change, a newer scan
or a superseded observer makes the earlier result stale.

Supply every IPv4 assignment, including addresses on ineligible links.
Distinct local addresses can share a prefix. Conflicting assignments of
the same local address make that source unavailable. The manager preserves
a healthy binding indefinitely. Otherwise it selects the lowest eligible
address per index and admits new owners in index order up to capacity.

Report a known discontinuity immediately, even when a replacement has the
same index and address. A rescan alone preserves existing owners. Confirmed
loss of continuity, observer failure or snapshot overflow retires all owners.
The platform observer must distinguish a request to rescan from actual loss.

Each owner future must check liveness before exposing resources, respond to
cancellation and join its work before returning. Use a generation child
token for a pending discovery attempt and check liveness before admission.
Cancellation blocks new and stale discovery submissions and denies a late
authenticated result, but stock Swarm cannot abort an already-dispatched
handshake. Cancellation never targets admitted connections. Poll `next_exit`
alongside observations and rescan after a worker exits. The manager charges starting and retiring
workers against the same limit until joined. Dropping the manager requests
cancellation. Await `shutdown` for deterministic cleanup.

### Discovery interface snapshots

The Host owns an [`InterfaceView`](../crates/rpc/src/topic/datagram/view.rs)
on the same LocalSet as its Datagram owners. Its `Interfaces` capability
authorizes access to current and future grants. The Host supplies the
capability through PID0's root `Membrane` extras. When `/boot/discovery.wasm`
exists under `WW_ROOT` and discovery is not opted out, stock PID0 launches one
supervised discovery Cell and forwards the root `discovery.interfaces` and
`discovery.connectivity` extras directly through the child's bootstrap extras.
Absence of the component or explicit opt-out disables launch. The
[P3 fixture](../tests/fixtures/topic/interfaces.md) exercises direct and
filtered delegation through PID0. The compiled production Cell has no Host
routing, network, runtime, identity, stat or authority fields. The stock FHS
includes `/boot/discovery.wasm`; effective composition honors replacement and
whiteout removal.

Publish a ready Datagram owner with a native `CandidateSink` server scoped
to the same generation. The view checks the Datagram epoch channel and
guards both grants. The Host remains responsible for matching the sink.
On discontinuity, call `withdraw` before asynchronous teardown. Use `clear`
on observation failure. Replacing an entry revokes its grants in the same
turn. Other entries keep their references and subscriptions. Dropping
the view disconnects watchers and revokes remaining grants. The Host still
owns worker shutdown. Epoch retirement invalidates reads and grants.

The sink proxy rechecks the grant at dispatch. Retirement wakes suspended
submissions and drops their futures. Retained grants hold a weak reference
to the sink. The native server must tolerate cancellation, enforce its own
admission budgets and commit without yielding. Revocation cannot retract a
hint already admitted.

Call `watch(0)` for a complete inventory, then pass the last revision to
wait for a change. Reconcile by generation within that view. Intervening
changes may coalesce. A custom PID0 can filter entries. Forwarding Host
revisions discloses the timing and count of hidden updates. An independent
counter and local generation keys can avoid that disclosure.

Each entry carries `listenSuffixes :List(Data)`. Each suffix is an
eligible binary multiaddr transport suffix: exactly `/tcp/<nonzero port>`
or `/udp/<nonzero port>/quic-v1`. A suffix cannot supply a host, zone
identifier or peer identity. The shared `discovery_types` helpers reject
invalid suffixes and bound the list to eight entries of at most 16 bytes.
An empty list permits request-only discovery. The list is data only.

`InterfaceView::publish` supplies the initial suffix list for a
generation. `InterfaceView::update_listeners` refreshes metadata for one
live generation. An identical list is a no-op. A changed list advances
the snapshot revision and preserves the generation key, both grant
clients and established subscriptions. Invalid metadata fails with
`Failed`; capacity exhaustion fails with `Overloaded`; a withdrawn or
stale generation fails with `TargetRevoked` or `StaleEpoch`.
`InterfaceGrants::update_listeners` requires the live generation and
refuses an older generation at a reused interface index.

`InterfaceGrants::serve_host` derives the initial suffix list from
`NetworkState`, which records the Host's actual bound listen addresses.
Only exact IPv4 `/tcp/<port>` and `/udp/<port>/quic-v1` listeners bound to
the interface-local address or unspecified IPv4 are eligible. The Host
sorts, deduplicates and bounds the projected suffixes to eight entries.
Listener add/remove revisions refresh metadata through
`update_listeners`; they never replace a healthy generation or its
grants. An empty list stays request-only.

The view retains only the current inventory up to a configurable limit
and one pending call across aliases. The fixture uses two entries.
These provisional bounds exclude caller-held replies and transport buffers.

### Discovery connectivity

[`rpc::discovery::ConnectivityView`](../crates/rpc/src/discovery.rs)
serves the Host-wide `Connectivity.watch(after)` capability. Its reply
contains `revision` and `connected`. Zero returns the current snapshot.
An older revision returns the latest snapshot immediately. The current
revision waits for a change without polling. A future revision fails.
One pending call is permitted across aliases; another call fails with
`Overloaded`. Dropping a call cancels its wait. Changes may coalesce.
Owner release disconnects pending and future calls. Epoch retirement
rejects pending and future calls with `StaleEpoch`. Revision exhaustion
closes the view without reusing a revision.

`ConnectivityView::set` advances the revision only when the Boolean
changes. Repeating the current value is a no-op and does not wake a
pending watch. The Boolean is true while the Host has at least one
authenticated, protocol-compatible Wetware connection. A nomination or
pending dial does not qualify.

`Net::run` records `ConnectionEstablished`, `Identify::Received` and
`ConnectionClosed` in a bounded tracker keyed by active connection ID.
Only Identify `protocol_version` equal to `wetware/0.1.0` marks an active
connection compatible; a connection is authenticated at establishment
but does not qualify until compatible Identify arrives. Closing a
compatible connection recomputes the Boolean across remaining
connections. `NetworkState` publishes the Boolean through a watch channel
and `ConnectivityView::drive` attaches one epoch-scoped view to it,
exiting on epoch retirement, owner release or a closed source. Stock PID0
forwards `discovery.connectivity` when it launches the discovery Cell from
`/boot/discovery.wasm`; the stock FHS includes that component and explicit
opt-out or an effective whiteout omits launch. The
[fixture](../tests/fixtures/topic/interfaces.md) exercises transitions
and watch cancellation through PID0.

### Production Host delivery

[`HostDiscovery`](../src/host/discovery/runtime.rs) is the production Host
owner for one kernel generation. When the Host `Bootstrap` carries the `Net`
discovery dialer and the effective kernel root contains
`/boot/discovery.wasm`, `Generation::run` resolves the shared
`DiscoveryEndpoint` rule and starts one runtime on the executor LocalSet with
the generation's exact epoch channel and `NetworkState`. It merges two clients
into the root `Membrane` extras as `discovery.interfaces` and
`discovery.connectivity`. Only PID0 receives these root extras. Stock PID0
forwards them directly to the narrow discovery Cell grant; `PolicyGrant`
continues to withhold root extras from the policy Cell and custom kernels
cannot acquire discovery authority from PID0.

Absence of `/boot/discovery.wasm` keeps stock discovery inactive: the Host
starts no observer, joins no multicast group, exports no discovery extras and
does not parse or inject `WW_DISCOVER`. When the component exists, an explicit
`--discover` selection supplied through `Bootstrap` overrides `WW_DISCOVER`;
otherwise the Host reads `WW_DISCOVER` and falls back to the ratified
`228.8.8.8:8822` default. Both the Host and PID0 use the same shared
`DiscoveryEndpoint` parser: overrides are canonicalized, `off` disables Host
multicast/observation and forwards `off` so PID0 disables launch before
requiring root extras, and invalid endpoints fail the generation closed. The
Host uses the resolved multicast endpoint for its Topic and passes the
canonical effective value to PID0 as `WW_DISCOVER`.

The runtime creates an `InterfaceView` and `ConnectivityView`, drives
connectivity from `NetworkState`, and runs
`InterfaceManager::watch_multicast` with a generation-scoped `DiscoverySink`.
Each eligible interface generation owns one multicast `DatagramTopic`;
`InterfaceGrants::serve_host` supplies listener-derived suffixes and refreshes
metadata without replacing the generation. The provisional production bounds
are 64 assignments, 8 owners, 8 published interfaces, 512-byte datagrams, 32
ingress queued messages and 16 egress queued messages. Normal shutdown cancels
the observer and connectivity drivers, joins local tasks and releases both
views, revoking grants and closing retained clients. Abrupt drop cancels the
drivers, clears published entries synchronously and lets tracked task cleanup
finish on the LocalSet. Epoch retirement invalidates the capability clients
before cleanup.

The stock `fhs-sources.json` includes `/boot/discovery.wasm`;
`std/discovery/fhs-sources.json` and `make fhs-discovery` remain an equivalent
operator-selected staging alias. Signed schema-2 packages and image upgrades
include or update the component, and an effective root can replace it or mask
it with a whiteout. Stock PID0 launches the discovery Cell by default; absence,
effective whiteout masking or explicit opt-out disables it without fallback.
Custom-kernel composition beyond filtering and physical LAN acceptance remain
separate. The
[production delivery test](../tests/discovery_delivery.rs) starts the
production `HostDiscovery` runtime with a deterministic interface-driver seam
that replaces the OS observer and multicast socket/Topic driver, feeds its
named extras into compiled production PID0 and the production Survey Cell in a
disposable in-memory image, and exercises actual `NetworkState`
listener/connectivity events, `InterfaceManager` generations, a per-interface
`DatagramTopic`, production `DiscoverySink` wiring through `serve_host`,
listener updates, passive/active transitions, generation replacement, shutdown
and epoch retirement. Native `CandidateSink` admission and stock SmartDial discovery dialing
are covered separately by the Host discovery tests.

### Production discovery Cell

The shared schema also carries the ratified packed Survey v1 `Packet` and
`Advertisement` wire structs. The [production Cell](../std/discovery/)
promotes the qualified fixture behavior, uses the shared bounded listen
suffix validation and production discovery capabilities, and sources origin
randomness and monotonic timing from WASI at runtime. Native library tests
pin the published wire vectors and deterministic state transitions. The
[controlled P3 tests](../tests/fixtures/topic/host/datagram/tests/discovery_cell.rs)
run the compiled component with production `InterfaceView`,
`ConnectivityView`, `DatagramTopic` and native `CandidateSink` servers,
including broad-membrane and missing-extra confinement rejections, and
[`discovery_delivery.rs`](../tests/discovery_delivery.rs) qualifies production
root extras through compiled PID0 to this Cell in a disposable environment.
Stock activation resolves explicit `--discover` before `WW_DISCOVER` then the
default, includes the component in the stock FHS, and disables Host and PID0
work on opt-out or effective absence; physical LAN qualification remains
separate. Native `CandidateSink` admission and stock SmartDial discovery dialing
(QUIC preference with native TCP fallback) are implemented by the Host
(`DiscoverySink`); ordinary OS routing is accepted for R3 and strict
outbound interface confinement is withdrawn as an R3 requirement. Discovery grants and nominations confer no
identity, membership or execution authority; the production Cell receives
only peer metadata and the two discovery extras. PID0 resolves an absent
`WW_DISCOVER` to `228.8.8.8:8822` and treats `off` as explicit opt-out before
requesting root discovery extras.

### Publication

`Publisher.publish(msg :Data) -> ()` acknowledges admission only. A Topic
can accept a publication with zero subscribers. The call must never wait
for a subscriber to consume a message. Success promises no delivery,
consumption, persistence, retransmission or delivery tracking.

Permission denial, revocation, excessive payload size and rate limits must
reject the RPC. Await the response to observe rejection. A transport failure
can leave admission unknown. Do not retry automatically.

### Delivery and cancellation

`T` describes the received message. Use `Topic(Payload)` for unchanged
bytes. Each subscription has an independent FIFO bounded by message count
and payload bytes. Bound registration count, publication size and admission
rate separately. Delivery is best effort. Retained messages stay in order.
For periodic announcements, prefer evicting the oldest queued message on
overflow. Numerical limits remain provisional.

Each subscription permits one outstanding `Consumer.consume(msg :T) -> ()`.
Its acknowledgement lets that worker dispatch the next message. Other
subscriptions progress independently. Do not retry failed callbacks.

Keep the returned `Subscription` alive. `cancel()` is idempotent while the
handle remains valid. Final release closes the registration when RPC observes
the last reference disappear. Cancellation, revocation and epoch retirement
must remove affected registrations, discard queued messages, wake idle or
blocked workers and release pending delivery work. A callback already in
progress may finish. Its completion cannot restart delivery.

### Observing termination

`Subscription.wait() -> ()` observes closure of one registration. A pending
wait retains only a receiver for the result. Keep a separate handle to stay
subscribed. Dropping a wait does not cancel the subscription. Concurrent
waiters receive the same outcome. Later calls through a valid handle read
that outcome again, even after another `cancel()`.

| Event | Result for a pending wait |
| --- | --- |
| Cancellation or final reference release | Success |
| Consumer disconnect reported by RPC | `Disconnected` |
| Other callback error | `Failed` |
| Grant revocation or shutdown | `TargetRevoked` |
| Epoch retirement | `StaleEpoch` |

The first closure records the result after removing the registration and
discarding queued messages. The server retains a fixed-size outcome and
omits consumer diagnostics. New calls still pass through the membrane.
A revoked or stale handle cannot recover an earlier result.

A wait can complete before the worker exits or an outstanding callback
finishes. It gives no delivery receipt. A caller that loses its own
connection might receive a transport error without learning the outcome.
There is no automatic resubscription.

### In-memory limits and ownership

The owner supplies `TopicLimits` for one instance. All grants on that
instance share the admission counter and registration budget. Rejected calls
consume no quota. A publication with zero subscribers consumes one admission.

The server admits at most `R = publications_per_second` messages in each
fixed one-second window starting at construction. **Any rolling second can
contain up to `2 × R` admissions.** For example, with `R = 2`, two admissions
at 999 ms and two at 1,000 ms are valid. The counter limits accepted
publications. It does not smooth bursts or limit attempted RPCs.

With `N = registrations`, the following bounds apply across all grants,
including workers still exiting after cancellation or revocation.

| Resource | Maximum per Topic |
| --- | --- |
| Delivery workers | `N` |
| Queued messages, including empty messages | `N × queue_messages` |
| Queued payload bytes | `N × queue_bytes` |
| Outstanding callback waits | `N` |
| Pending `Subscription.wait` observers on active registrations | `16 × N` |
| Payload bytes in outstanding callbacks | `N × payload_bytes` |

The provisional limit is 16 pending waits per registration across aliases.
Additional waits return `Overloaded`. A slot becomes available when the
server drops a pending wait. Completed registrations need no waiter slots.

The server shares one payload copy among receiving FIFOs. Each FIFO charges
the full length and evicts its oldest queued messages until both limits
permit insertion. These bounds describe logical delivery work. They exclude
incoming requests, transient copies, retained client references, allocator
overhead, transport buffers and work continuing at the consumer.

`publisher()`, `subscriber()` and `combined()` each return a client and a
separate `Revoker`. Calling `revoke()` stops all subscriptions on that grant.
Callback failure ends only the affected registration. Explicit cancellation
removes the registration from fan-out before replying. Its worker still
counts toward the registration limit until it exits. Dropping the owner
requests shutdown. Await `shutdown()` to join all workers while the
`LocalSet` is running. Retained grants hold weak references to the Topic
state. Old handles cannot cancel a replacement registration.

The [P3 integration tests](../tests/fixtures/topic/README.md#production-integration)
show how a trusted provisioner passes a grant to an ordinary Cell.
Keep the owner and revoker with the provisioner. Select `publisher()`,
`subscriber()` or `combined()` and put only the selected client in
`NamedCapabilities`. Use `encode_exports` in the Cell's `GraftBuilder`
to populate `Membrane.extras`. The Cell retrieves the reference with
`system::get_extra`. The export key is local to the graft. Provisioning
requires no `Network`, `Routing` or `Runtime` grant.

The experimental cases retain their streaming publisher and separate wire
IDs. Their callback measurements do not measure acknowledged publication.

## Portable user identity

`authority::UserId` identifies an Ed25519 identity public key across Hosts.
Each Host separately decides which login credentials map to that identity
and which capabilities to issue. Rotating a login credential preserves the
ID. Replacing the identity key changes it. Even when one key serves both
roles, login requires explicit authorization. An ID alone conveys no rights.

### Canonical v1 bytes

The wire value is exactly 49 bytes. Offsets start at zero. Byte values use hexadecimal.
Offsets and lengths use decimal.

| Offset | Bytes | Meaning |
|---|---|---|
| 0 | `00` | Identity multihash code |
| 1 | `2f` | Payload length, 47 bytes |
| 2–12 | `77 77 3a 75 73 65 72 3a 76 31 00` | ASCII `ww:user:v1` and one NUL byte |
| 13–14 | `08 01` | libp2p PublicKey protobuf field 1, Ed25519 |
| 15–16 | `12 20` | Field 2, length 32 |
| 17–48 | 32 bytes | Canonical compressed Ed25519 public key |

The versioned domain separates user IDs from transport peer IDs even for
the same key. The identity multihash embeds the complete tagged key. A
decoder can validate the key offline without a key lookup or a second
copy of the key. A digest would shorten the ID but require the original
key to check its encoding. The ID exposes the public key and permits
correlation across Hosts. It proves neither possession nor enrollment.

Require a canonical compressed point in the prime-order subgroup. Reject
the identity point, weak keys, invalid points and alternate encodings.
Decode the multihash and tagged Ed25519 protobuf, derive the ID again,
and compare all 49 bytes. Reject other codes, lengths, domains, field
orders, key types and trailing data.

The first [golden vector](../crates/user-id/src/lib.rs) uses the
first Ed25519 public key from RFC 8032 §7.1. Both lines use hex.

```text
key  d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a
id   002f77773a757365723a76310008011220d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a
```

The Cap’n Proto `UserId` struct in [system.capnp](../capnp/system.capnp)
wraps the canonical bytes in its `bytes` field. Native code validates the
field with `UserId::from_bytes`. A future text format could use unpadded
lowercase base32 with a multibase prefix (80 characters total).

### User Terminal login

The client authenticates the pinned Host PeerID and opens only
`/ww/0.3.0/terminal` before presenting a single-use `Signer`. A native client
selects the pin from the personal Host identity, a trusted profile, a PeerID,
or an explicit multiaddr with terminal `/p2p`. The Host identity and the
caller’s login credential are independent; the default personal installation
uses `~/.ww/identity` for both. A profile may select another validated login
credential. The client uses a fresh transport identity in either case.

The client derives the signing domain from the verified pin. The Host
derives the expected domain from its own local PeerID. Both use the
reserved service identifier. Neither takes the destination from the
challenge, login credential or policy.

| Field | Encoding |
|---|---|
| `peer-hex` | Lowercase hex of the canonical binary `PeerId::to_bytes()`, including the multihash prefix |
| Domain | `ww-user-login/ww/0.3.0/terminal/peer/<peer-hex>` |
| Payload type | `/<domain>/challenge` |
| Payload | `uint64_be(nonce) || uint64_be(epochSeq)` (exactly 16 bytes) |

Use the existing libp2p `SignedEnvelope` framing. Sign the domain,
payload type and payload in order, each prefixed by its unsigned varint
byte length. Return the protobuf envelope in `Signer.sign`. The
[golden vectors](../crates/authority/src/user_login.rs) include both the
signing input and complete envelope.

Terminal verifies the signature, payload type and exact challenge before
policy lookup. It checks the epoch again at grant commit. A proof binds
the Host and service. It contains no transport connection identifier or
channel binding. Each new login requires a fresh proof.

An unsupported protocol ends negotiation before signer presentation.
Never retry an older user Terminal or substitute the application domain.

### Execution generation

Regenerate bindings from [system.capnp](../capnp/system.capnp) and
[registration.capnp](../src/kernel/registration.capnp). Rebuild the Host,
CLI, PID0, policy, Glia consumers, services and fixtures together. Use the
generated interface IDs for each method profile. Older execution protocols
are incompatible. Signed Host and deployment descriptors both require the
`wetware-host-pid0-p3-v2` compatibility profile.

The [guest library](../std/system/src/lib.rs) embeds the little-endian
`Executor` interface ID in a `ww.execution` custom section. The component
digest covers this section. The [package checks](../crates/cell/src/packaging.rs)
require exactly one matching section for PID0, policy, status, discovery,
Glia driver and shell when present. [Boot preparation](../src/kernel/preparation.rs)
checks the effective kernel and selected services after overlays.
Plain Wasm commands need no execution marker. The marker declares wire
compatibility only. Verify the selected bytes and check deployment epoch
liveness separately.

Use a generation-specific protocol and authenticated designation for remote
execution grants, including callbacks. The [remote fixture](../tests/fixtures/remote-executor/README.md)
uses `remote-executor-checkpoint-r3`. Keep unrelated vat protocols unchanged.
A spawn-only borrower can use the designated Executor without inspecting it.
[Listener registration](api/wasm-guest.md#listener-targets) also requires
Host evidence for the target, including when a guest hands it back.

### Trusted policy boundary

`Terminal.login` accepts a `Signer`. Terminal verifies the challenge
and passes `AuthenticatedIdentity` to the installed policy. Trusted native
code selects a callback with `TerminalServer::with_user_policy` or the
registered policy Cell with `TerminalServer::with_registered_policy`.
Only trusted user policies bind a `UserId` to a local `SessionGrant`. Callers of
`Authority.guard` and `VatListener.serveAuthenticated` can select methods
on capabilities they supply. Their profile names and recipient keys never
supply an administrative identity.

Terminal sends the verified 32-byte Ed25519 public key to `AuthPolicy.authorize`.
When PID0 registers an effective execution ceiling, Terminal also supplies
a fresh [execution issuer](#execution-issuance-contract).
`TerminalServer::with_policy_cell` omits issuance. The policy returns
denial or a `UserId` and a session `Membrane`.
The adapter rejects missing or invalid IDs and missing session capabilities.
A disconnected policy fails closed. Terminal applies its own deadline.
The local `SessionGrant` holds the binding until commit. The login result
contains only the session and status information.

Every holder of `AuthPolicy` can request a session for a public key.
The RPC carries no proof of possession. Keep the export private to the
trusted installer and Terminal. The policy must construct each session
from the capabilities it intends to distribute. The epoch guard limits
their lifetime but cannot decide which capabilities belong in a session.

The default decision union arm denies access. A grant requires both fields.
Another language can implement the service without adopting Rust's
credential store or method profiles. A Glia binding would need to
preserve the capability reference across the asynchronous reply.

### Execution issuance contract

The [Host factory](../src/launcher_issuance.rs) stages grants for one verified login.
An explicit [prepared allocation](native-cells.md) enables the corresponding
container route independently of Wasm. Only the trusted policy receives the `ExecutionIssuer`.
Keep the issuer private. The policy can wrap or retain grants. Terminal
cannot inspect which grants the policy placed inside the session.

1. The [registrar](../src/kernel/registration.rs) intersects PID0's
   `ExecutionCeiling` with Host restrictions. The `runtime` and `direct`
   scopes authorize issuance independently. Omitting either scope withholds
   that route. Omitting the ceiling withholds both. Stock PID0 requests
   `wasm.any` and `acquireWasm` on each route and inherits Host fuel limits.
   An image-only direct registration cannot issue a Runtime. ContainerStore
   issuance is a separate Host opt-in and is not encoded in this ceiling.
2. After proof verification, Terminal starts one [attempt](../crates/authority/src/execution.rs)
   for the effective ceiling. `AuthPolicy.authorize` receives the verified
   key, optional `execution` issuer, optional named `applications`, and an
   independent `availableContainerStore` offer from the same attempt. When
   Runtime issuance is available, `availableRuntime` contains `any` for each
   eligible backend and the permitted `acquireWasm` flag. `ExecutionScope`
   is an issuance and attenuation descriptor, not a capability: identity
   selections bound Runtime issuance and `Runtime.withLimits` attenuation;
   it never grants acquisition. Its `acquireContainers` field is retired
   semantically; ordinal `@3` remains as `retiredAcquireContainers` only for
   wire compatibility and true values are rejected. `acquireWasm` is
   unchanged. The request template never discloses an allowlist. The Host
   enforces the actual ceiling. Never substitute PID0's Runtime.
3. `ExecutionIssuer.runtime(scope, limits)` requires an explicit nonempty
   [scope](api/wasm-guest.md#runtime).
   `ExecutionIssuer.executor(executable, limits, singleUse, acquire)`
   binds inline bytes with `acquire = false` or
   a canonical raw Wasm CID with `acquire = true` and separate authority to
   retrieve that identity. A container grant binds an authorized selected
   manifest and platform with `acquire = false`. Reject unresolved locators.
   `ExecutionIssuer.containerStore()` stages an independent, epoch- and
   owner-bound acquisition capability when the Host offers it. Runtime,
   Executor and ContainerStore issuance are independent; none implies
   another. The issuer performs no provider reads, image resolution or
   compilation during login. Each attempt can stage 16 grants and retain
   16 MiB including selections and descriptors. Each component is limited
   to 8 MiB. Dropping references does not refund usage.
4. Policy must await the requested grants before returning its decision.
   Call `attempt.seal()` immediately on reply. All aliases then lose issuance
   authority. Move the resulting `ExecutionCommitment` into `SessionGrant`
   with the same decision's validated `UserId` and guarded session. Calls
   dispatched to pending grants fail immediately, including pipelined calls.
   Dropping either handle discards the pending constructors. A denial, timeout,
   cancellation, malformed reply or losing login must drop the handle.
5. In `TerminalServer::login`, serialize commitment with generation retirement,
   the connection deadline, disconnect and the single-use decision. Keep the
   existing epoch borrow and the generation's readiness lock through
   session installation and activation. The listener and Terminal share
   one absolute deadline. RPC connection shutdown closes admission before
   the driver finishes flushing. The listener tracks each login question
   until commitment. A received `Finish` makes its retained parameters
   unreadable before a policy reply can activate staged grants. Commitment
   means local session installation.
   It does not require the remote caller to acknowledge receipt. Use
   `commitment.commit_in_epoch(user_id, &self.epoch_rx, &current, || builder.set_session(session))`.
   Only successful installation activates the grants. Preserve rollback of
   the single-use flag on error. Notify the supervisor only after success.
   No policy RPC, second watch borrow or await belongs in this section.
   The `commit_for_test` adapter is for native tests only.

The execution grant fixes the owner for every derived Executor. A delegate
can supply a child Membrane but cannot change that owner. The native server
forwards the original spawn parameters to preserve invocation provenance.
Epoch retirement blocks new admission and stale handoffs. Existing owning
Process references retain their normal lifetime semantics.

### ContainerStore acquisition capability

`Membrane.graft` carries an optional `ContainerStore` field independently of
`Runtime` and executable selections. Possession authorizes acquisition only.
It grants no preparation, profile approval, Runtime or execution authority.
A session with only `ContainerStore` can pull images but cannot run them.
Owning Runtime or an Executor does not imply store access, and existing
prepared images remain executable without `ContainerStore` authority.

`ContainerStore.acquire(source, platform)` accepts one registry reference or
one `/ipfs/<cid>` UnixFS directory root containing a standard OCI layout.
It operates within Host-configured acquisition boundaries: the supported
`linux/arm64` profile, configured default registry/endpoint and Host Kubo
configuration, and the Host cache path. Granular registry or repository
allowlists are deferred. Acquisition uses the shared content-deduplicated Host
OCI cache and the same verified layout rules as local `ww pull`: select one
explicit `linux/arm64` platform, retrieve only selected dependencies, preserve
exact compressed layer blobs, verify descriptors, compressed digests and
ordered expanded diff IDs, and publish `index.json` only after verification.
Malformed, altered or incomplete layouts fail without publishing a selectable
image. The result carries the exact selected `ContainerImage` manifest CID,
platform, pinned distribution reference and transfer counters; host paths stay
private. The pinned reference is distribution provenance, distinct from the
manifest execution identity.

ContainerStore staging is inert until login commit, binds the committed
`UserId`, and retires with the epoch. Acquisition operations are attributed to
that user. Shared cache entries never merge authority or attribution: each
acquisition and active use is attributed to the committed owner of its
capability, while cache hits still recheck execution authority independently.
The stock owner policy selects an offered store independently of Runtime or
native execution routes. A replacement `AuthPolicy` can grant, omit or
delegate it per verified key. Host configuration owns acquisition boundaries;
policy output cannot widen them. In the separate cache-management slice, Host
configuration will also own cache limits and eviction policy.

Shared-cache capacity limits, bounded concurrent acquisitions, LRU eviction,
active-workload protection and persistent accounting belong to a separate
cache-management slice; per-user quotas and bandwidth limits are deferred. This
acquisition slice retains the per-acquisition bounds in `native-oci` and the
single-writer layout lock. `ContainerStore` acquires and verifies OCI content
only. Runtime preparation remains lazy and belongs to the separate
execution-integration slice: Runtime prepares authorized images on demand and
caches prepared results under resource limits; transparent `ww run` requires
`ContainerStore` when content is missing and never retries after an
authorization denial, preserving immutable image identity throughout
resolution, preparation and execution. See
[ContainerStore boundaries](designs/container-store.md).

### Stock policy Cell

The Host checks for `/boot/auth.wasm` in the same verified directory as
`/boot/kernel.wasm` in the effective FHS. An absent entry leaves the user
Terminal disabled. A directory, symlink or failed lookup fails preparation.
With a policy file present, the Host supplies a private registrar only in
PID0's root `Membrane` under `auth.register`. The registrar checks the
Host-local invocation origin against PID0's root RPC. PID0 must complete
[`Registrar.install`](../src/kernel/registration.capnp) before returning
from `initialize`. The Host calls `PolicyService.ready` on the candidate
`AuthPolicy` export without sending a credential. The Host checks the
generation before and after the call and again at readiness. A repeated
graft cannot replace the registered policy. PID0 owns the policy Process
and must exit if the Process fails. Deployment then retires the generation.

The Host reserves `/ww/0.3.0/terminal` for this generation and admits logins
only after readiness. Each stream receives a single-use Terminal.
PID0 no longer publishes a stock command service. All ordinary command
admission uses the user Terminal and the active policy selected by the FHS.

Stock PID0 uses the registrar's presence as the Host's selection result.
PID0 reads `$WW_ROOT/boot/auth.wasm`, calls `Runtime.load` and spawns an
ordinary Cell with argument zero `auth`. PID0 passes only
`WW_ROOT=/ipfs/<effective-root-cid>` in the environment. The policy can
read files such as `$WW_ROOT/etc/users` through the existing verified WASI
file path. A separate mount can supply these files. The policy defines
their names and format. Keep private keys out of the FHS.

The policy exports `PolicyService` with `system::serve`. The Host can call
`ready` before the Cell finishes setup. A policy must delay success until
it can authorize requests. The [Rust fixture](../tests/fixtures/policy-cell/README.md)
uses a promised capability that resolves after configuration and graft.
PID0 drains and discards stdout. Only the RPC handshake signals readiness.
The existing PID0 initialization deadline bounds setup. PID0 retains the
owning `Process` and observes `Process.wait` during registration and normal
operation. Any exit, including status zero, or a failed wait stops PID0.
Deployment retires the generation without automatically restarting the policy.

#### Personal owner policy

Signed R3 packages bundle the [Rust owner policy](../std/owner-policy/src/lib.rs)
at `/boot/auth.wasm`. For development, `make owner-policy` builds the same
policy as `target/owner-policy.wasm`; the [stock PID0 tests](../tests/fixtures/policy-cell/README.md)
mount it at `/boot/auth.wasm` over a development image. The development target
does not modify an installed FHS.

The principal uses the same persistent Ed25519 key for Host identity and
Terminal login. The policy derives a PeerID from the verified login key and
compares it with the Host `peerId` supplied by PID0. Only a match yields
the canonical `UserId` and an owner session. The client's ephemeral transport
PeerID plays no role in the decision. No enrollment file is required.

Each successful authorization creates a fresh session with Host peer
metadata, `Stat`, available networking and routing capabilities, and
`Authority.guard`. After matching the owner, the default policy requests only the Wasm
portion of `availableRuntime`, including permitted Wasm acquisition.
An [operator profile](native-cells.md#policy-and-lifetime) can add one
manifest to that request or select an exact direct Executor without Runtime.
Independently, when `availableContainerStore` is offered, the owner policy
requests `ContainerStore` and includes it without requiring Runtime or a
native route. A container offer alone does not enable execution. Terminal
binds each resulting capability to the owner's `UserId` at login commitment.
A failed issuance request fails login.
The session omits `Identity`. Keep the persistent identity outside the image
and all mounts.

The stock owner selects only `glia.source`, `glia.wat` and `glia.shell` from
`AuthPolicy.authorize.applications`. Each name identifies a constrained
Executor. The Host never appends capabilities to the policy's session.
A replacement policy can copy just `glia.source` to `Membrane.graft.extras`
and omit Runtime and `command.executor`. The user can then compile a file
but cannot execute the result through that session. Policies may
ignore the optional list. No application offer grants container authority.

The Host derives image pins and sizes from the authenticated managed FHS
capture. It checks each role against the direct Wasm ceiling. Staging
retains only metadata for up to 16 image slots totaling at most 16 MiB
per attempt, independently of the policy's existing RPC quota. Terminal
activates the constrained Executors with the same committed user and
epoch as ordinary grants. On first use the Host verifies the effective
tool files against the signed inventory and Wasm CIDs. Source and
shell resolve the effective standard library, including overlays and
whiteouts. WAT uses just the driver and assembler. Successful acquisition
is local to that grant.

Each generation constructs its own bindings. An authoritative Stem replaces
the managed baseline as the root source. It supplies no managed capture,
so those generations receive no installed Glia offers. The Host never
inherits tool authority from a retired epoch.

Stock PID0 copies the effective generation's verified `/bin` directory CID
into the policy bootstrap. The owner policy discloses that list as
`commandPath` on each successful session graft. If no directory was selected,
the list is empty. A replacement policy can withhold the list, reorder entries
or supply its own immutable directory CIDs, independently of execution grants.

Stock `ww run NAME` selects search entries from `WW_PATH`. When unset, the CLI
implicitly searches `@host`; an explicit empty value disables named lookup.
`@host` expands the authenticated session's ordered `commandPath` list in
place, while other entries name local directories, directory CIDs, `/ipfs/`
paths or `/ipns/` paths. Immutable entries use `Runtime.load` with
`Executable.unixfs` and require a Runtime with traversal rights. The CLI
verifies the loaded Executor's canonical executable CID without fetching
executable bytes for immutable named resolution. Search configuration
grants no execution or retrieval authority.
A disclosed CID can identify part of a Host's deployment even when the content
is public. Retirement closes the old session but cannot revoke copied metadata.
The Host does not look up or pin policy-selected paths at login.

Existing installations require explicit migration. Before activating this
policy, review any selected `/boot/auth.wasm` for how it handles execution
issuance. Preserve operator policies and existing keys. Legacy command grants
and obsolete command-specific settings were retired; they do not enroll users
or authorize migration.

#### Sharing a Host and rotating credentials

Run a daemon under its own Unix account with its own `~/.ww/identity`.
Sharing a machine gives another account no grants. The personal policy
admits only the Host key. To admit other users, select a trusted replacement
policy at `/boot/auth.wasm`. Keep the daemon key and all client keys outside
the FHS.

1. Give each user the trusted Host PeerID for their
   [Host profile](cli.md#host-selection-and-profiles). Each user can select
   their existing identity or create a login key with
   `ww keygen --output ~/.ww/credentials/office`.
2. Verify each user's public login key through your enrollment process.
   Map the verified public key to the user's stable [UserId](#portable-user-identity)
   in the policy. Choose the grants separately for each user. For example,
   give Alice a Runtime and read/write access to a service. Give Bob only
   the read method, including on references the service returns.
   [The test policy](../tests/fixtures/policy-cell/src/policy.rs) illustrates
   these decisions. Its fixture keys and file format are for tests only.
3. Select policy code and any public mapping data through the
   [effective FHS](images.md). A local mount can supply each file separately.
   For a shared update, select a root CID containing the policy and map via
   a signed IPNS record or the finalized head of the Solidity Atom contract.
   Both [Stem sources](images.md#stem-coordination) select a deployment.
   Check which local overlays take precedence over those files.
4. Test each profile with `ww auth check --host office` and an operation
   that requires a specific grant. Authentication alone does not grant
   `Stat` or execution. To rotate a key, map the replacement to the same
   `UserId`, remove the old mapping and activate the new generation.
   Check that the old key receives a denial and the new key has the intended
   grants. Changing a client profile alone cannot revoke a credential.

An epoch change retires existing sessions and delegated references.
Authenticate again when needed. Stagger clients across Hosts that follow
the same Stem. If Terminal reports busy, wait before trying a new login.
For a denial, check the selected key and active mapping. A disconnect
leaves the outcome of an application call unknown. Check the outcome before
repeating any operation.

#### Stock delegation

The policy is trusted code. Stock PID0 creates a separate `Membrane` and
forwards these references without further attenuation. The Host's existing
epoch checks and operator limits still apply. Custom kernels can choose a
different grant.

| Root graft field | Stock policy Cell |
| --- | --- |
| `peerId`, `stat` | Copied peer metadata and the live `Stat` capability |
| `commandPath` | The prepared generation's optional `/bin` directory as a zero- or one-entry list |
| `network.stream` | `StreamListener` and `StreamDialer` |
| `network.vat` | `VatListener` and `VatClient`, including raw service publication |
| `network.http` | `HttpListener` and `HttpClient` independently when present. The dialer retains the configured destination limits. |
| `routing` | `Finder` and `Announcer` |
| `authority` | `Authority.guard` can construct a Terminal for a supplied capability. |
| `identity` | Withheld. Stock PID0 keeps node signing private and copies only the public `peerId` metadata. |
| `runtime` | Withheld. PID0 alone uses the root Runtime to load the policy. |
| `extras` | Withheld, including `auth.register`. |

PID0 retains its root `Membrane` and the policy `Process`. The policy bootstrap
contains no Executor. At generation activation, a replacement `/boot/auth.wasm`
inherits the same distribution ceiling. Only the selected policy receives the
private [execution issuer](#execution-issuance-contract) during verified
authorization. The policy can withhold execution, request narrower grants or
deny the Host principal. All ordinary command admission uses the authenticated user Terminal and active policy.

A holder of `Identity` can call `Identity.signer` for any nonempty domain,
including Terminal challenges. A policy holding that capability could
authenticate as the node to a remote service that trusts the node key.
For example, a delegated Executor grant for that key could supply an Executor.
Stock PID0 therefore withholds the entire `Identity` capability. The Host
still verifies each user's signed response and supplies the verified public key
to the policy. Custom kernels can explicitly delegate `Identity` from
their root graft.

Terminal checks the epoch before dispatching policy work and again while
committing a successful result. A new epoch invalidates the registration,
the issued session and references obtained through it. The recursive
guard checks subsequent calls. It does not roll back work already started.

## Capabilities exposed at bootstrap

`Membrane.graft()` returns the typed surface below. Every successful graft has
a non-empty `peerId`. An ordinary child receives only the authority held by its
parent-selected `Membrane`; withheld capability pointers are null. `identity`
requires a configured signing key. The HTTP dialer requires at least one
`--http-dial` grant. The root HTTP dialer enforces each grant during connection
establishment and on redirects. See [boot options](cli.md#options).

| Capability | What it does |
|------------|--------------|
| **peerId** | Stable copied node identity metadata |
| **stat** | Snapshot listen addresses and connected-peer count without peer records |
| **network** | Grouped nullable stream, vat, and HTTP listener/dialer references |
| **routing** | Nullable `Finder` and `Announcer` references |
| **runtime** | Load WASM binaries and obtain scoped Executors |
| **authority** | Construct a policy-bound `Terminal` over one explicit capability |
| **identity** | Host-side Ed25519 signing; the private key never enters WASM |
| **extras** | Dynamically named application-defined capability references |
| **commandPath** | Ordered immutable UnixFS directory CIDs. Empty unless explicitly disclosed. |

`routing.finder` and `routing.announcer` are separate references. Delegating
one does not delegate the other. Canonical routing-key derivation is the
optional pure `wetware:routing/key@0.1.0` WIT import, not an RPC capability or
graft export.

The wire-side `StreamListener`, `StreamDialer`, `VatListener`, `VatClient`,
`HttpListener`, and `HttpClient` references are leaves in `network` groups.

Host-issued delegated capabilities are epoch-guarded: they fail with
`staleEpoch` once the on-chain head advances. Re-grafting a child Membrane does
not add authority. The Host terminates the old PID0 and starts a fresh PID0 for
the new generation. Epoch guards do not revoke arbitrary capability
references that were not issued by the host.

### Delegate per-Cell fuel authority

An Executor holder with derivation authority can restrict fuel for each
Cell started through a derived Executor. For example, the following Rust
client inherits the lifetime ceiling and restricts nominal grant authority to
25,000 units per epoch. A synchronized settlement can charge bounded excess.
See [fuel grants and accounting](designs/fuel-scheduling.md#authority-and-grants).

```rust
let mut request = executor.with_limits_request();
let mut fuel = request.get().init_limits().init_wasm();
fuel.reborrow().init_lifetime().set_inherit(());
fuel.init_per_interval().set_restrict_to(25_000);
let reply = request.send();
let derived = reply.pipeline.get_executor();
```

Pass `derived` to a child or listener that may start Cells under these limits.
Two spawns can each consume their own epoch allowance. Aliases of a single
Process share that Cell's Store. An aggregate client budget requires a
separate admission policy.

Method profiles must explicitly allow `withLimits @2` for further derivation.
Grant `spawn @0` and `executableCid @1` independently. Derive a restricted
Executor before delegating only spawn. Guard each capability separately,
including returned Process and ByteStream capabilities. Combining methods
across sibling grants would broaden access through their shared interface ID.
`KeyMethodAuthorization` keeps method, revocation, and epoch checks on
capabilities passed back to a service in the same session. Custom session
issuers that accept guarded references as listener targets can use
`membrane_with_guarded_handoff` to preserve the same checks. The generic
`membrane` constructor restores identity on same-lineage parameter handoff.
See the [Executor wire contract](api/wasm-guest.md#executor).

### Filesystem content access

Cells do not receive an explicit filesystem capability over the membrane.
Filesystem substrate is fixed by the trusted execution context:

- an Executor created from `Runtime.load(executable)` has a private empty
  read-only root because those bytes have no associated FHS image;
- an image-backed cell retains its actual `CidTree`-rooted read-only image;
- each process has a separate writable `/tmp`, removed with that process and
  inaccessible through sibling filesystem namespaces;
- `/ipfs/<cid>/...` materializes only when the active image root or explicit
  pinset/cache wiring supplies that CID. Without applicable wiring, the path
  fails instead of falling back to global host services.

Use regular WASI-aware guest file I/O against paths under the image root or
explicit `/ipfs/<cid>/...` paths. The WASI virtual filesystem and its reachable
CID tree govern guest path I/O. The guest VFS has no namespace resolver for
`/ipns/...` or `/ipld/...`. The membrane governs RPC capability authority.

Known-CID cache wiring is execution-context state, not a child-visible control
capability. A child cannot replace or widen it. Host-internal Kubo operations
can resolve image layers, populate caches, manage pins, and publish content.
Those operations are not a guest content-read surface.

Filesystem access is also resource-scoped. The Host supplies one finite
filesystem authority to every execution context, while each Cell receives a
separate logical-I/O allowance and cleanup root. Process setup reserves that
root and its cleanup authorization before creating private directories or
preopens. Cancellation closes new work but retains already-admitted operations
and native results until installation or disposal, then removes `/tmp` and any
private image root before publishing cleanup completion. Generation replacement
and process `wait()` therefore rely on an explicit filesystem completion proof;
a dropped result channel or stopped guest is not itself cleanup proof.

This does not mean a CAS read has no node effect. A read can fetch over the
node's network, pin and materialize blocks on disk, occupy cache budget, affect
cache timing, and cause eviction/unpin work. Those bounded cache effects are
intentional substrate effects, not node-control authority.

### Provider routing and content control

`routing::Finder` authorizes bounded provider discovery. `routing::Announcer`
authorizes provider assertions under the Wetware host PeerID. Announcer
registrations remain local only while at least one owner lease is active. The
final owner release stops WAN and LAN registration and future republication;
records already distributed to other peers expire naturally. Provider routing
exchanges provider records; it does not read content bytes.

No current guest capability provides persistent content mutation or IPNS
publication. WASI `/tmp` remains private and ephemeral. Image and `/ipfs`
access are read-only.

## Local mount snapshots

`ww boot ./config:/etc/app` explicitly selects local content for immutable
capture and publication. Guest filesystem reads use the retained IPFS DAG;
they do not reopen host paths or receive ambient host-filesystem authority.
CLI operations apply after the authoritative head and namespace images.
Stem updates replay the same frozen operations, including targeted files and
directories. See [local snapshots](local-snapshots.md) for capture restrictions.

## Capability lifecycle

1. Trusted PID0 grafts epoch-scoped host capabilities
2. A parent constructs or selects each ordinary child's narrow `Membrane`
3. To gate a remotely published capability, trusted configuration attaches
   an explicit policy and publishes the resulting `Terminal(Session)`
4. An epoch advance stales host-issued guarded capabilities
5. The host prepares and pins the new effective root while readiness is closed
6. The Host starts a fresh PID0 for the rooted generation

## Revocation

A CID already handed to a cell remains copyable knowledge; it is not a
confidential capability. Whether it is readable depends on the applicable
image root and optional known-CID CAS wiring. RPC revocation works two ways:

- **Epoch advance.** `EpochGuard` (`crates/authority/src/epoch.rs`)
  invalidates every RPC capability bound to the old epoch. Method
  calls fail with `staleEpoch`. The Host replaces PID0; ordinary children have
  no ambient refresh path.
- **Targeted recipient revocation.** A per-recipient `RevocationGuard`
  invalidates already-issued RPC sessions for that policy decision without
  advancing the global epoch. Removing the policy binding also denies new
  logins. The guard mechanism is implemented, but
  `VatListener.serveAuthenticated` does not yet return a deployer-facing
  management capability
  that can trigger key-scoped revocation or replace bindings. Until that
  pre-alpha API lands, generic published services use epoch advance for
  operator-triggered invalidation.
- **Kill and respawn under a different image root.** A different root Atom is
  one source configuration. The new Cell receives the selected root CID.
  The old process's memory ends with that process; previously shared content
  knowledge is not revoked.

Both lifecycle checks use the same call-guard substrate as method policy.
The Host's `Deployment` coordinates the local epoch lifecycle and publishes
epoch transitions. Atom and IPNS are selectable source adapters; static
deployments use the same Host lifecycle without a source task.

## Cap'n Proto schemas

Schema definitions live in `capnp/`:

- **`system.capnp`** — Membrane, Stat, Network, Routing, Export, Runtime,
  Executor, Process, ByteStream, StreamListener, StreamDialer, VatListener,
  VatClient, HttpListener
- **`auth.capnp`** — Terminal, Signer, Identity, Authority policy constructor
- **`routing.capnp`** — independent Kademlia provider `Finder` and `Announcer`
- **`http.capnp`** — HttpClient
- **`discovery.capnp`** — SocketAddress, Datagram, Transport, CandidateSink, Interface, Interfaces, Connectivity
- **`topic.capnp`** — Topic, Publisher, Subscriber, Consumer, Subscription, Payload

Epoch lifecycle state is host-owned in `authority::Epoch`
(`crates/authority/src/epoch.rs`).

Build scripts generate typed Rust bindings. `Export { name, cap }` survives
only for application-defined `Membrane.extras` entries.

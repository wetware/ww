# Checkpoint 2A — Datagram and candidate grants

The operator selects a trusted discovery Cell to interpret datagrams and
nominate peers. The Host controls where, when and whether to dial. A
nomination establishes no peer identity, membership or execution authority.

## Authority graph

The trusted provisioner exports two independent references through
`Membrane.extras`. Neither reference supplies a Router, a socket or a dial
method. The Host and Cell now use separate bindings generated from the
[shared discovery schema](../../../capnp/discovery.capnp). Checkpoints 2A
and 2B used the [original fixture schema](https://github.com/wetware/ww/blob/ce4da462ecec175be7c6998c7d2dfa27605694ca/tests/fixtures/topic/datagram.capnp).
The production identifiers differ. Rebuild the Cell and Host together.
The fixture uses the [production Datagram adapter](../../../crates/rpc/src/topic/datagram.rs).
The [live tests](multicast.md) use the production Host multicast owner.
The recording sink and test driver remain experimental. CandidateSink uses
a fresh interface ID after submit changed from one transport candidate to a
bounded candidate list; earlier callers and sinks fail at interface dispatch
rather than reaching the recording sink.
The [production Topic API](../../../capnp/topic.capnp) stays unchanged.

| Reference | What the Cell can do | What the Host determines |
| --- | --- | --- |
| `Topic(Datagram)` | Publish bytes and register a `Consumer(Datagram)` | Interface generation, multicast group, UDP port, receive metadata and queue limits |
| `Subscription` | Cancel or observe termination | Registration lifetime and cleanup |
| `CandidateSink` | Submit a binary PeerID and a bounded list of proposed IPv4 socket addresses with TCP or QUIC v1 transports | Transport selection, interface generation, address eligibility and admission limits |

The [Cell](src/datagram.rs) gives the Host only a callback reference for
`consume(Datagram) -> ()`. The test harness also supplies a separate
`Control` reference for barriers and result reporting to subscribed Cells.

**Source metadata is ordinary data.** The Host supplies the observed UDP
source address and payload together. The test Cell takes the source IP
and reads a proposed TCP port and peer ID from fixture bytes. For example,
a source of `192.0.2.22:49001` can yield a proposal for `192.0.2.22:43144`.

A sink holder can also nominate `192.0.2.77:43145` without receiving any
datagram. The Host checks eligibility independently of packet history.
The fixture policy accepts both TCP and QUIC v1 on ports 43144 and
43145. Each candidate carries a transport; the fixture-local Survey
submission sends a one-candidate TCP list explicitly. An invalid port fails
with `Failed` and spends the shared attempt budget without recording a
candidate.
The sink grant determines the interface even when two interfaces have
the same subnet, local address, index and Topic name. Operators must
trust holders of this grant to select appropriate hints. Revoking the
Topic alone leaves nomination authority intact.

The provisioner pairs both grants with the same generation for stock
discovery. The fixture also deliberately gives a Cell a Topic on link A
and a sink on link B. A nomination from that Cell uses B. Retiring B
rejects further nominations while A keeps delivering datagrams. The Host
cannot infer the sink scope from the source IP or the Topic reference.

## Host model and lifetime

The [Host fixture](host/datagram.rs) accepts controlled receive events.
It checks the generation object, ingress index, destination group and
port, source and truncation. The Host passes eligible observations to
`DatagramPort::observe`, which checks the source port and payload size.
A private publisher places the
four IPv4 octets, two UDP port bytes and payload in one bounded
[`InMemoryTopic`](../../../crates/rpc/src/topic.rs) message. An adapter
per subscription converts the message to `Datagram` and awaits the Cell's
acknowledgement. No lookup or per-packet capability is required.

Cell publication records bytes in the generation's fixed multicast outbox.
Success acknowledges local admission only. It cannot inject receive metadata.
The Host never waits for a subscriber to acknowledge publication.

The sink checks revocation, generation and epoch before charging a shared
attempt budget. It checks the peer ID encoding, excludes the Host's own ID,
and checks the destination before recording a hint. These steps do not
yield to another task. A rejected hint does not fail the callback.

The grants and Host port hold weak references. A retained fixture scope
checks `DatagramPort::check` before charging a nomination. Dropping the
Topic owner immediately invalidates the port. Explicit retirement also
joins the delivery workers and the outbox cleanup task. Retained records contain
inert interface identity for assertions. Reusing an index cannot revive a
retired grant. Epoch changes invalidate both grants. Individual Topic and
sink grants remain independently revocable.

### Provisional budgets

| Resource | Fixture limit |
| --- | --- |
| Payload | 96 bytes, plus six internal receive metadata bytes |
| Ingress | 64 admissions per fixed second per Topic |
| Delivery | Two registrations per Topic, two queued frames per registration, drop oldest, one outstanding callback each |
| Recorded egress | Separate 64 admissions per fixed second per Topic, two queued messages and 192 bytes to `239.1.2.3:44000` |
| Destination | Eligible unicast in the controlled `192.0.2.0/24`, excluding self, TCP or QUIC v1 port 43144 or 43145 |
| Peer ID | At most 64 bytes before parsing |
| Shared sink budget | Six attempts per fixed second and three total records across grants and generations |

Fan-out can produce duplicate nominations. Each attempt spends budget,
including malformed input. One holder can exhaust the shared window.
Adjacent windows can admit twice the single-window allowance across a
boundary. The fixture retains records until the test ends. These limits
cover application state and admission work, excluding transport, allocator
and Wasm memory.

## Qualification

Run `cargo test --locked -p rpc --lib topic::` for the native adapter
and underlying Topic regressions. The [adapter tests](../../../crates/rpc/src/topic/datagram/tests.rs)
use controlled observations and no sockets. They cover separate admission
windows, blocked callbacks, cancellation, failure, revocation, owner release
and structured shutdown.

Run the [fixture commands](README.md) with the pinned P3 toolchain.
The `topic-fanout` target includes seven [Datagram tests](host/datagram/tests.rs).
For a focused rerun after `topic-probe` with the default target directory, use

```sh
TOPIC_WASM="$PWD/target/wasip3/wasm32-wasip3/release/topic_probe.wasm" \
  cargo test --locked --manifest-path tests/fixtures/topic/host/Cargo.toml \
  --test fanout datagram:: -- --test-threads=1
```

Ordinary P3 Cells exercise separate grants, denied casts, metadata, fan-out,
overload and revocation. The native harness also calls retained grants
directly to check policy failures and exact retirement errors. RPC barriers
control callback progress. The harness advances the submission clock.

Checkpoint 2A uses no sockets. [Checkpoint 2B](multicast.md) adds opt-in
IPv4 multicast tests. Physical LAN qualification, Survey and PeerStore changes
remain outside this fixture; stock activation is qualified separately.

## Ratified stock discovery decisions for [#1043](https://github.com/wetware/ww/issues/1043)

These decisions describe stock behavior. The fixture uses its own controlled
group and does not read startup configuration.

- Run the discovery Cell from `/boot/discovery.wasm`. The stock FHS includes
  the component; if it is absent or removed by effective whiteout composition,
  stock discovery stays disabled.
- Resolve the multicast endpoint in descending precedence. An explicit
  `--discover` value overrides `WW_DISCOVER`; the default is
  `228.8.8.8:8822`. `off` (case-insensitive) explicitly opts out and disables
  stock discovery. Enabled endpoints accept only an IPv4 multicast address and
  a nonzero port. The Host passes the effective value to PID0, which passes it
  to the Cell as `WW_DISCOVER` in its environment. The environment value
  describes the endpoint. Only the delegated Topic authorizes communication.
- Set the outgoing UDP multicast TTL to 1. Bind reception and egress to
  the selected interface generation.
- The stock Cell derives the candidate IP from the datagram source and
  nominates one bounded candidate list using the advertised TCP/QUIC v1
  listener suffixes. It must not probe address ranges. The Host retains
  scheduling, authentication, protocol compatibility checks, bounded PeerStore
  admission and expiry.

**Intentional RFC 5771 deviation.** The default honors
[Go Circuit's discovery endpoint](https://github.com/gocircuit/circuit/blob/master/cmd/circuit/main.go#L82).
[IANA reserves 225.0.0.0 through 231.255.255.255](https://www.iana.org/assignments/multicast-addresses/multicast-addresses.xhtml).
[RFC 5771 §13](https://www.rfc-editor.org/rfc/rfc5771.html#section-13)
prohibits applications from using those addresses. TTL 1 limits forwarding
but does not change the reservation or prevent conflicts on the LAN.
Operators can override the default with a site-selected multicast endpoint.

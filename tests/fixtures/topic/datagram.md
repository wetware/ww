# Checkpoint 2A — Datagram and candidate grants

The operator selects a trusted discovery Cell to interpret datagrams and
nominate peers. The Host controls where, when and whether to dial. A
nomination establishes no peer identity, membership or execution authority.

## Authority graph

The trusted provisioner exports two independent references through
`Membrane.extras`. Neither reference supplies a Router, a socket or a dial
method. The [fixture schema](datagram.capnp) adds a value type and a sink.
The [production Topic API](../../../capnp/topic.capnp) stays unchanged.

| Reference | What the Cell can do | What the Host determines |
| --- | --- | --- |
| `Topic(Datagram)` | Publish bytes and register a `Consumer(Datagram)` | Interface generation, multicast group, UDP port, receive metadata and queue limits |
| `Subscription` | Cancel or observe termination | Registration lifetime and cleanup |
| `CandidateSink` | Submit a binary PeerID and proposed IPv4 socket address | TCP transport, interface generation, address eligibility and admission limits |

The [Cell](src/datagram.rs) gives the Host only a callback reference for
`consume(Datagram) -> ()`. The test harness also supplies a separate
`Control` reference for barriers and result reporting to subscribed Cells.

**Source metadata is ordinary data.** The Host supplies the observed UDP
source address and payload together. The test Cell takes the source IP
and reads a proposed TCP port and peer ID from fixture bytes. For example,
a source of `192.0.2.22:49001` can yield a proposal for `192.0.2.22:43144`.

A sink holder can also nominate `192.0.2.77:43145` without receiving any
datagram. The Host checks eligibility independently of packet history.
The sink grant determines the interface even when two interfaces have
the same subnet, local address, index and Topic name. Operators must
trust holders of this grant to select appropriate hints. Revoking the
Topic alone leaves nomination authority intact.

## Host model and lifetime

The [Host fixture](host/datagram.rs) accepts controlled receive events.
It checks the generation object, ingress index, destination group and
port, source, truncation and payload size. A private publisher places the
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

The grants hold weak references to the generation's scope. Retirement drops
the scope and shuts down the production Topic, including its delivery workers.
Retained records contain inert interface identity for assertions. Reusing an
index cannot revive a retired grant. Epoch changes invalidate both grants.
Explicit Topic revocation and sink revocation remain independent.

### Provisional budgets

| Resource | Fixture limit |
| --- | --- |
| Payload | 96 bytes, plus six internal receive metadata bytes |
| Ingress | 64 admissions per fixed second per Topic |
| Delivery | Two registrations per Topic, two queued frames per registration, drop oldest, one outstanding callback each |
| Recorded egress | Two messages per generation to `239.1.2.3:44000` |
| Destination | Eligible unicast in the controlled `192.0.2.0/24`, excluding self, TCP port 43144 or 43145 |
| Peer ID | At most 64 bytes before parsing |
| Shared sink budget | Six attempts per fixed second and three total records across grants and generations |

Fan-out can produce duplicate nominations. Each attempt spends budget,
including malformed input. One holder can exhaust the shared window.
Adjacent windows can admit twice the single-window allowance across a
boundary. The fixture retains records until the test ends. These limits
cover application state and admission work, excluding transport, allocator
and Wasm memory.

## Qualification

Run the [fixture commands](README.md) with the pinned P3 toolchain.
The `topic-fanout` target includes five [Datagram tests](host/datagram/tests.rs).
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

## Proposed amendments to [#1043](https://github.com/wetware/ww/issues/1043)

- Identify the supervised discovery Cell as an operator-selected system
  application trusted to interpret traffic and nominate peers.
- Replace the source-bound proof requirement with ordinary UDP source
  metadata and a separately delegated, generation-scoped candidate sink.
  Require the Host to reject stale grants and ineligible destinations.
- Assign source-IP selection from advertisements to the default Cell.
  Preserve the ban on address-range probing. The Host must independently
  bound nominations and retain scheduling, authentication, protocol
  compatibility, PeerStore admission and expiry.

The fixture uses no sockets. Physical multicast, actual dialing, Survey,
PeerStore changes, activation and disconnected-LAN qualification remain open.

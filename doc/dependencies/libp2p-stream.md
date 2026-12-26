# Inbound stream admission and Cell-owned stream withdrawal

Wetware uses the workspace path dependency `vendor/libp2p-stream` for all
consumers of `libp2p-stream`. Each Wetware commit pins the complete dependency
source. To obtain its exact Git tree ID, run
`git rev-parse HEAD:vendor/libp2p-stream`. A clean checkout and the root
`Cargo.lock` suffice to select the patch.

## Provenance

The outbound withdrawal baseline is
`14f8c83a3af92c42c50c4d8c6714a66c0e0ea35e`, vendor tree
`49c1a1ff55e11a46448d29e5e21b9759d94acbc6`. Checkpoint 1 used vendor
tree `a5c93c3c354ee372b28624f537a4dbcf5e7e822b`. The reserved registration
patch produces vendor tree `27e98c3c05baf5a9ff2555b592970c9d6cf0466c`.

The source distribution is the crates.io package `libp2p-stream 0.5.0-alpha`,
archive SHA-256 `f601608210b097bfd4433de5fd262fdfddc89b70ebdb00fb7f2f10c2f5ffb677`.
The package's `.cargo_vcs_info.json` identifies upstream commit
`7171dce2f90c05ba7892d4ba926abb1881db27c7`, path `protocols/stream`.
The vendored directory includes the normalized package manifest, original
manifest, upstream tests and MIT license. The root lockfile supplies resolved
dependencies. [Upstream source](https://github.com/libp2p/rust-libp2p/tree/7171dce2f90c05ba7892d4ba926abb1881db27c7/protocols/stream)

To inspect local source changes, verify the registry archive checksum, extract
the archive and compare its `src/` directory with `vendor/libp2p-stream/src/`.
The Wetware adapter in `crates/rpc/src/vat_dial.rs` opts Cell-owned VAT opens
into withdrawal. Ordinary callers use `Control::open_stream`. The Swarm remains
the locked registry dependency `libp2p-swarm 0.48.0`.

## Outbound withdrawal

The patch replaces the outbound message queue with a removable FIFO. It uses
`linked-hash-map 0.5.6`, already present in the base lockfile. Preconnection
queues transfer to the selected handler by reference. The same FIFO serves
ordinary and withdrawable opens. A withdrawal group serializes its seal and each
request's registration with handler claim. Queue shutdown disposes unclaimed
requests. The Swarm retains any upgrade that the handler has already emitted.

## Inbound admission

[Host policy](../../src/host/streams.rs) selects
`Behaviour::with_reserved_inbound_slot` for raw streams, both VAT modes and the
user Terminal. The provisional limits are **48 per registration, 96 per
Host and 250 ms pending**. The [original synchronized workload](../../tests/fixtures/policy-cell/recovery.md#qualification-findings-at-28307d43)
lost 45 of 48 streams. A 16-slot variant still lost 27 on shared-executor
TCP. A listener can now absorb the entire measured burst even when no
dequeue interleaves. Two ordinary listeners can hold 95 streams together.
The user Terminal and one ordinary listener can each hold 48.

Across three local [qualification trials](../../tests/fixtures/policy-cell/admission.md),
the longest successful queue wait was 16.32 ms. A subsequent staged TCP
burst reached 52.05 ms. Neither measurement bounds listener scheduling delay.
Measure queue time separately from the time to authenticate and use a
grant. Only the former needs to fit the pending deadline.

### Contention at the Host limit

Two stalled listeners can refill every ordinary slot before another service runs,
even across successive expirations. When the Host queue is full, an
arrival can displace the newest entry of a longest queue if that queue
has at least two more entries than the arriving registration. Among ties
the newest tail loses its slot. The registry replaces the entry under
the same lock and drops the displaced stream after releasing the lock.
The per-registration limit still applies first.

With no pending Terminal stream, 95 ordinary streams trigger the same
displacement rule. Two queues at depths 48 and 47 can yield slots to a
third until the depths reach 32, 32 and 31. No service can displace the
last stream of another service. At 95 ordinary singleton queues, another
ordinary arrival is refused. The Host can still admit the first
Terminal stream. When the Terminal holds more than one entry, excess
entries compete under the same rule as ordinary entries.

### User Terminal reservation

The Host sets aside one pending slot throughout the Swarm lifetime.
[`NetworkState::bind_user_terminal`](../../crates/rpc/src/user_terminal.rs)
calls `Control::accept_reserved`. The registry marks exactly one live
registration ID. A service name, signing domain or peer cannot select
this operation. Raw listeners and both named VAT modes use ordinary
`Control::accept`, including services named `terminal` and `command`.
Dropping the protected registration clears its ID and queued entries.
The slot remains protected across gaps between generations.

The [live VAT budget](../../crates/rpc/src/connection_budget.rs) belongs
to the Host's shared `NetworkState`. For an aggregate ceiling `C` from
`WW_MAX_INBOUND_RPC_CONNECTIONS` (default 64), protect `min(2, C - 1)`
permits. With two permits, applications can hold one. The
Terminal can still use both if there are no active application VATs. At one permit ordinary service remains possible
but binding a user Terminal fails before readiness.

Both named VAT modes acquire an application permit first and then an
aggregate permit. Aggregate refusal releases the application permit.
The user Terminal can acquire any free aggregate permit. Both checks
are nonblocking. [ManagedRpc](../../crates/rpc/src/managed_rpc.rs) owns
the charges through driver teardown, including when a supervisor is
cancelled. Replacing a generation cannot reset either budget. A stale
application session can retain capacity until teardown even though its
authority has already expired. Standalone embedded VAT listeners retain
their own budgets. Raw byte streams use separate live limits.

The reservations protect admission against application load. Existing
Terminal clients can exhaust the protected capacity before a caller
presents credentials. The Host still checks readiness, epoch, proof,
deadlines and policy. A fresh dial still needs transport capacity
(16 pending and 64 established connections per direction).
No request is retried or replayed.

### Lifecycle

The [inbound registry](../../vendor/libp2p-stream/src/inbound.rs) stores
one arrival-ordered list. Each listener takes the earliest stream matching
its own registration. A stalled listener cannot block another listener's
dequeue. The RPC listeners use Tokio cooperative polling so a continuously
refilled queue yields executor time to other tasks. Each scan examines at
most the aggregate number of pending entries.
Idle registrations have no preallocated stream queues.

1. `Handler::listen_protocol` snapshots protocol names and the last
   registration ID under one lock. The selected name must belong to that
   snapshot. A higher ID on completion proves the name was rebound.
   The handler discards late results, even for an identical protocol name.
2. On negotiation completion the handler checks registration identity,
   expires old entries and checks both bounds. One insertion charges both
   limits. No handler awaits a slot. The registry releases its lock before
   waking tasks or dropping streams.
3. One `futures-timer` deadline drives expiry in `Behaviour::poll`, even
   when a listener never polls. Admission and dequeue also check age.
   A delayed Swarm poll can delay disposal but cannot make an expired
   entry eligible. No per-stream timer task runs.
   Check `max_wait_us` on successful deliveries and
   expiration counts together when assessing scheduler delays.
4. Removing an entry releases both charges. On delivery the listener
   checks the generation and any readiness gate and tries the existing
   live budget synchronously before dispatch. No second waiting queue
   exists. Authenticated VAT and user Terminal include queue residence
   in the login deadline through `IncomingStreams::next_with_arrival`.
   A pending stream carries no authority. Epoch retirement takes priority
   over a ready backlog. Existing guards still check admission and use.
5. Listener drop unregisters the name and drains that registration.
   Handler drop removes work for its connection. Swarm shutdown drains
   all pending streams and wakes surviving listeners. The accounting
   identity in `Control::inbound_stats` is
   `accepted = pending + delivered + expired + closed + evicted`. Rejections before
   insertion have separate [Host events](../logging.md#inbound-admission).

Each pending entry retains a negotiated transport stream, peer, connection,
registration ID and arrival time. The queue reads no application payload.
Transport flow control still permits buffering. For example, 96 initial
Yamux receive windows of 256 KiB represent 24 MiB of credit. QUIC has
different limits. The pinned `libp2p-quic 0.14.0` defaults allow 10,000,000
bytes per stream and 15,000,000 per connection. The stream count bounds
retained handles. Process RSS also depends on payloads and transport state.
A shorter deadline reduces the time available to accumulate data in one
burst. A fast sender can still fill the available credit before expiration.
Under sustained pressure, faster turnover also admits more streams per
second. This can increase CPU use and retained QUIC receive buffer capacity.
Quinn can retain storage for frame descriptors after dropping unread
payloads. Zero pending streams does not imply zero transport allocations.

Changing the QUIC stream receive window also affects active transfers
and all other protocols on both inbound and outbound connections.
See the [QUIC memory measurements](../../tests/fixtures/policy-cell/admission.md#quic-memory-tradeoffs).
Measure long-path throughput before selecting a different transport limit.

## Maintenance

Keep the native withdrawal receipt, handler claim, and lost-channel error
classification under review together. A claimed upgrade belongs to the Swarm.
Handler destruction cannot certify that upgrade's termination. Wetware needs a
native result, plus local disposal and worker join, before releasing the charge.
Review the error provenance again on each dependency update.

The patch keeps protocol names, negotiation bytes, `Control::accept` and
the `IncomingStreams` item type. `Behaviour::new` keeps the one-slot
default. After shutdown, `accept` fails through the existing
`AlreadyRegistered` error and surviving listeners terminate. The patch
adds a direct dependency on the already locked `futures-timer` crate.
On each upgrade, verify that the Swarm captures `InboundOpenInfo` with
the advertised protocols and returns it unchanged on negotiation.

Remove the inbound patch when upstream provides equivalent bounded
handoff, service isolation, protected registration identity, idle expiry, accounting
and cleanup.
Rerun the [memory, TCP and QUIC regressions](../../tests/fixtures/policy-cell/README.md#inbound-admission)
and the vendored handler race tests. A larger upstream channel alone
cannot reject a negotiation completed against a retired registration.

Replace the path dependency when upstream also supports equivalent
request identity, pre-claim removal, and terminal evidence. Qualify queue and shutdown races,
P3 kill and trap, sibling progress, process capacity, and ordinary admission
cost against the candidate revision. See the [outbound lifecycle](../outbound-rpc-lifecycle.md).

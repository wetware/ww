# Dynamic discovery grants through PID0

The [shared schema](../../../capnp/discovery.capnp) generates bindings
in `authority` on the Host and `system` in the guest. The fixture exercises
the [production server](../../../crates/rpc/src/topic/datagram/view.rs)
with injected interface changes and a bounded recording sink.

## Authority

The [native harness](host/datagram/tests/interfaces.rs) launches an
ordinary P3 Cell in the [PID0 role](src/interfaces.rs). Its root
`Membrane` provides four extras. Only PID0 receives the test Executor.
PID0 passes `discovery.interfaces`, `discovery.connectivity` and the
harness barrier `control` through a child bootstrap `Membrane`. It spawns
one discovery Cell and holds its owning `Process` through exit. Neither
the root membrane nor the Executor goes to discovery. The child checks
that it has no Runtime, network or routing grants.

The direct path forwards the same `Interfaces` and `Connectivity`
capabilities. The custom PID0 implements `Interfaces` itself, omits the
first generation from each result and removes QUIC v1 suffixes from
visible rows. It forwards the Host revision, so hidden changes can wake
the child. At revision 2 the filtered list is still empty. The wakeup
discloses change timing, and revision differences reveal how many Host
updates occurred. A custom kernel can keep its own revision counter,
advance it only on visible changes and use view-local generation IDs.
This is optional. The fixture forwards Host revisions.

The view authorizes retrieval of current and future grants. The Host
issues a pair of existing `Topic(Datagram)` and `CandidateSink` references
per generation. The generation number only correlates entries across
snapshots. The references confer authority. A recorded nomination grants
no identity, membership or execution rights.

## Snapshot behavior

| Input or event | Observable result |
| --- | --- |
| `after = 0` | Read a complete snapshot, including the initial empty list at revision 1. |
| Older nonzero revision | Return the latest complete list immediately. |
| Current revision | Wait for a change without polling. |
| Future revision | Fail the call. Revisions belong to one view. |
| Another call while waiting | Return `Overloaded`, including through an alias. |
| Observer failure | Revoke every entry and publish an empty list. A new observation can repopulate the same view. |
| Owner release | Revoke entries and disconnect pending and future reads. |
| Epoch retirement | Reject the pending read, future reads and calls on retained grants with `StaleEpoch`. |

On the LocalSet, the server subscribes to the revision channel before
reading the revision. No await separates capacity checking, registration
and comparison. It reads the final revision and copies the entries in one
synchronous turn. A pending call holds a channel receiver and an epoch
guard. It holds no strong reference to the view. Dropping the call drops
the receiver and frees the slot.

Each row also carries bounded `listenSuffixes :List(Data)`. Native
tests exercise listener addition, withdrawal, the empty request-only
list, distinct lists on multiple interfaces and a custom PID0 suffix
filter. `listeners_and_connectivity_through_pid0` checks that a
listener-only update advances the revision without replacing generation
keys, grants or subscriptions. The child keeps delivering through its
existing subscription after each update. The same test drives
`ConnectivityView` transitions and cancels its pending watch while both
P3 connections remain open.

The provisional qualification limit is two entries per view. Each view
stores one revision and permits one pending read across all aliases.
Updates revoke removed grants before publishing the new revision. Unchanged
entries reuse both clients. The child retains one subscription per live
generation. Native tests check that 128 replacements without a reader
release the superseded recording sinks and Topic revokers and keep one
current entry. Retained replies can keep revoked references alive.
They cannot restore either right. Revoking a grant does not join the
underlying Datagram workers. The harness separately retires each owner
after the child exits. The two-entry limit applies to the view. It excludes
separately owned resources, teardown, caller-retained snapshots, transport
buffers, runtime allocations and the harness trace. It does not impose a
request rate limit. The [Datagram budgets](datagram.md) still apply.

## Reproduction and coverage

Run the [ordinary fixture commands](README.md) or select these tests from
the repository root with the P3 toolchain configured.

```sh
make -f Makefile -f tests/fixtures/topic/probe.mk topic-probe
TOPIC_WASM="$PWD/target/wasip3/wasm32-wasip3/release/topic_probe.wasm" \
  cargo test --locked --manifest-path tests/fixtures/topic/host/Cargo.toml \
  --test fanout interfaces:: -- --test-threads=1
```

Both P3 paths apply revisions 1, 2, 3, 5, 6, 7 and 8. The harness holds
the child after revision 3. It replaces one interface twice and verifies
that old references fail while the other subscription still delivers.
The next read skips revision 4. The child reports the cumulative number
of successful subscriptions and the current count at every barrier.
Callbacks submit to the bounded recording sink. A one-byte publication
to the controlled outbox confirms each successful nomination.

Both paths remove a link and recover from observer failure in the same
child. The custom path cancels a pending watch while both P3 connections
stay open. The direct path retires the view epoch during a pending watch.
The fixture uses injected changes and a test Executor. It exercises no
stock kernel activation, OS observation, physical networking or Survey.

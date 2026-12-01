# On-demand fuel inspection

A trusted native caller can attach a `FuelInspector` to a prepared `Proc`
before the first run poll. The handle identifies one Store incarnation in
one Host process. Its clones share a bounded mailbox and one admission
permit. Enrollment adds an optional request owner to the Store. Both enrolled
and ordinary Stores follow the same scheduling path. A request lets the
caller observe a supported boundary while the Store owner drives execution.
The separate `FuelObserver` records events for integration tests.

## Request and observation boundaries

`FuelInspector::inspect` admits one outstanding request, including an
unread response. Concurrent readers receive `Busy`. A requester sets a
timeout capped at one second. An idle Store may reach no eligible boundary
before the deadline. Timeout delivery requires progress on the requester's
executor.

A successful grant installation, an intermediate positive-refill rearm,
or a synchronized exhaustion decision can service a pending request. The
Store can also service requests while it holds an actual epoch wait.
Ordinary linked imports create no inspector receipts or snapshot opportunities.
Serving a request never opens an epoch, grants authority or resumes the guest.

Invocation finalization and Store destruction close the mailbox.
Pending and subsequent requests can return `OwnerStopped` while a native
caller still retains the `Proc`. An existing snapshot retains its identity
and capture time. Check `FuelInspectionSnapshot::age()` when interpreting it.

## Reading a snapshot

| Field or group | Interpretation |
| --- | --- |
| `policy` | `Scheduled` means both ceilings are unbounded. `Oneshot` means at least one ceiling is finite. Check `total_remaining.is_some()` for finite lifetime authority and `epoch_limit.is_some()` for finite per-epoch authority. `Some(0)` is finite. |
| `desired_quantum` | Fixed quantum selected before startup. Remaining authority can limit the active grant. |
| `authority_grant`, `total_remaining`, `epoch_remaining`, `epoch_limit` | Active logical grant and authority ledgers. An absent limit is `None`. Remaining ledgers reflect the last debit. |
| `physical_accounting_baseline`, `physical_remaining`, `yield_reserve` | Physical balance used to calculate spend. The installed balance includes the reserve. A missing read is `None`. |
| `opened_epoch`, `published_epoch`, `pending_epoch` | Store's opened allowance and independently read Host publication. The Host may have advanced since the allowance opened. The retained `pending_epoch` field is `None`. |
| `last_applied_grant` | Most recent successful installation, with its physical balance, interval, quantum and ledger values at installation. |
| `last_settlement` | Most recent exact retirement visible at capture, including physical spend and its owning epoch. Delivered snapshots report `Slice`. Missing history is `None`. |

`FuelState::Running` identifies a guest-resume boundary. `Suspended` identifies
an actual epoch wait. At synchronized lifetime exhaustion a queued reader can
observe `Exhausted`. If a lower-bound terminal debit establishes lifetime
depletion, inspection closes. A retained caller can read that separate
disposition through `Proc::terminal_fuel()`. Finalization records an exact
terminal charge in the aggregate metric and closes the mailbox without
serving another request. A retained inspector therefore cannot deliver a final
receipt for an ordinary return or direct WASI exit.

## Retained lifetime exhaustion

The [operator socket](../observability.md#inspect-one-executor-child) registers
a dormant selection handle before execution. An operator selects a live child
by ID after launch. The Store accepts selection at an eligible boundary,
including an existing epoch wait. Until the Store accepts selection, the
reader can receive a pending response. A late snapshot reports
`history_before_selection: unavailable`. Previous grants and settlements
are absent. A fresh selection starts a new observation interval.

Once enrolled, the Store records one immutable receipt when it commits lifetime
exhaustion. Later reads return `retained: true` and the receipt's age. A
synchronized decision reports the exact prior settlement when observed.
For a decision reached during invocation finalization, `terminal_charge`
reports the disposition of the last installation. A lower-bound debit
leaves `physical_remaining` unavailable. An ordinary return, cancellation,
or trap cannot create an exhaustion receipt solely by closing the mailbox.
The native `inspect` method continues to request fresh observations.

## Native diagnostic compatibility

Use `desired_quantum` for the configured size, `authority_grant` for the live
grant and `last_settlement` for the spend of one completed exact retirement.
Snapshot fields `ewma_initialized`, `avg_ratio`, `ratio_scale`, `min_quantum`
and `max_quantum` were removed. The Rust ratio getter `FuelEstimator::avg_ratio`,
`sched::RATIO_SCALE`, and the `avg_ratio` field of the `fuel.boundary` trace
were also removed.

The hidden test type `FuelEpochObservation` drops `avg_ratio` and
`host_calls_this_epoch`. Exhaustive matches on `SettlementBoundary` must
handle `Slice` and `WasiExit`. The former `HostReturn` variant has no
per-import replacement.

## Native example

Build a WASI P3 command and run the local reporter. The first invocation uses
the default scheduled policy. The second supplies a lifetime budget of 1,337
units and an epoch allowance of 10,000.

```sh
cargo run -p cell --example inspect_fuel -- command.wasm
cargo run -p cell --example inspect_fuel -- command.wasm 1337 10000
```

The reporter queues a request before executing the command. With the physical
reserve of 1,024 units, the second invocation's first grant authorizes 1,337
units and installs 2,361 physical units. See [Cell fuel scheduling](fuel-scheduling.md)
for grant selection, terminal accounting and the aggregate metrics.

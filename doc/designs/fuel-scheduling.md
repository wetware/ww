# Cell fuel scheduling

A Cell has one Wasmtime Store. The Store owns the fuel installation shared by
all guest tasks, including P3 siblings. The scheduler decides how much guest
work to authorize and when the Process must give the executor another poll.

## Authority and grants

The Store keeps a fixed desired quantum and independent optional lifetime
and epoch limits. Each grant is the smallest of the desired quantum and the
remaining finite balances. A remaining balance of one unit permits a one-unit
grant.

| Lifetime limit | Epoch limit | Behavior when a limit is reached |
| --- | --- | --- |
| Absent | Absent | Keep scheduling the Cell. |
| Finite | Absent | Terminate when lifetime authority reaches zero. |
| Absent | Finite | Suspend ongoing work until a new epoch opens. |
| Finite | Finite | Check lifetime exhaustion first. Suspend ongoing work if only epoch authority is depleted. |

`Executor.withLimits` intersects each requested `restrictTo` with the
receiving Executor's corresponding ceiling. Omission and `inherit` preserve
that ceiling. A zero epoch restriction fails before the caller receives a
derived capability. Each successful spawn initializes independent Store
balances from the effective limits. Derivation alone starts no Cell.
See [delegating fuel authority](../capabilities.md#delegate-per-cell-fuel-authority).

An installation consists of a logical grant and additional physical fuel.
For a grant of 1,337 and a reserve of 1,024, Wasmtime receives 2,361 units.
The scheduler records the installation after both engine setters succeed.
Retirement takes ownership of the installation once. At a synchronized
settlement, physical spend is the difference between installed and remaining
fuel. Each finite ledger subtracts that spend, saturating at zero. The
settled-unit counter includes any measured excess over a logical limit.

### Desired quantum and legacy callers

The default desired quantum is 1,000,000 units. The Store chooses its quantum
once, before startup. Settling an installation debits consumption. Rearming an
interval or replacing a grant preserves the chosen quantum.

| Input to `Executor.spawn` | Authority and tuning |
| --- | --- |
| Omitted policy or `scheduled` | Inherit both Executor ceilings. The desired quantum is 1,000,000. |
| `oneshot.totalBudget` | Finite lifetime authority, including when the caller supplies zero or `u64::MAX`. Zero rejects executable instantiation. |
| `oneshot.maxPerEpoch` | Cumulative allowance for each epoch and upper bound for the desired quantum. Zero selects 10,000,000. Positive values are capped at 10,000,000. |
| `oneshot.minPerEpoch` | Lower bound for the desired quantum. Zero selects 10,000. The effective lower bound is capped at the effective `maxPerEpoch`, including when that cap is below 10,000. |

Intersect both normalized oneshot limits with the receiving Executor’s ceilings.
For tuning, a legacy oneshot spawn clamps 1,000,000 to the
normalized range before the first grant. Previously the first desired quantum
was always 1,000,000, and the range governed subsequent adjustments. For example,
a floor of 2,000,000 and an epoch limit of 5,000,000 now select 2,000,000
for the first and all subsequent grants, subject to remaining authority.

Trusted native callers can pass a `FuelScheduler` to
`Builder::with_fuel_scheduler`. `FuelScheduler::new(x)` fixes the desired
quantum at `min(x, 10_000_000)` for the entire invocation. A positive quantum
below 10,000 is valid. A zero quantum fails before guest entry.
`FuelScheduler::new_oneshot` accepts the same limits as the wire policy.
`FuelEstimator` and `Builder::with_fuel_estimator` are deprecated compatibility
names. `quantum()` reports the selected quantum. Native callers accessing
`ComponentRunStates::fuel_estimator` directly must use
`ComponentRunStates::fuel_scheduler`. Mutable `Proc::store` access is private.

## Execution boundaries

`Builder::build` validates the command before creating its Store. The first
poll of a run method consumes the prepared command before any potentially
suspending operation. Dropping an unpolled borrowed future preserves admission.
No later call to a run method on an admitted `Proc` can start a second invocation.

1. Install the initial grant before running guest start functions. After
   successful instantiation, settle any observed startup spend before admitting
   command execution.
2. Wasmtime calls `Store::fuel_refill_hook_async` after a successful positive
   refill and its configured yield, before compiled code reloads fuel.
   At that synchronized boundary the scheduler can rearm the same grant or
   retire it before applying the next decision.
3. Worker 0 advances the shared engine epoch and publishes its paired sequence
   every 10 ms. The synchronized epoch slow path exposes old-epoch spend.
   The synchronous deadline callback settles the old installation before it
   opens the latest published epoch and applies its decision. Coalesced ticks
   open one allowance. If fuel runs out between epochs, the positive-refill
   path can hold the Store while waiting for renewal. A closed epoch clock
   ends that wait with an error.
4. The execution owner retires the last live grant after the inner future
   releases its Store borrow. Finalization runs synchronously on completion,
   error, timeout, cancellation or unwind.

Ordinary linked imports keep the live installation. The scheduler makes its
next decision at a fuel, epoch or execution boundary.

## Executor handoff and reserve

The Store carries a remaining handoff allowance across grant replacements and
epoch changes. It arms each active interval for at most the smaller of the
remaining grant and remaining handoff allowance. A new installation cannot
enlarge that allowance. The initial handoff distance is 10,000 charged units.

The scheduler counts outer Process polls. Its synchronous call hook records
the poll number on entry to host code. At a typed positive refill the engine
has retained the Store across its yield. A changed poll number proves an
outer executor handoff during that interval and permits a countdown reset.
The same call hook observes raw guest entry and return, captures direct WASI
exit evidence, and invalidates stale terminal samples before possible guest
reentry.
A Store-releasing P3 wait can run a sibling during the same outer poll.
When a handoff is due without a witness, Wetware holds the Store, wakes the
outer task and returns `Pending` before resuming execution.

The compiler uses a sparse checkpoint interval of 1,024 charged units.
Starting with a positive active balance, a checked segment can exceed that
balance by at most 1,023 units. The 1,024-unit physical reserve leaves at
least one unit for the refill callback on supported spill-and-reload paths.
With the carried 10,000-unit handoff allowance, the outer-poll bound on
metered work increases from 10,255 to 11,023 units. Native work, GC and bulk
operations have variable elapsed cost. The 8 MiB executable admission limit
applies independently. The [engine dependency contract](../dependencies/wasmtime.md)
identifies the paired compiler and runtime changes.

In the GNU ARM64 VM, the 1,024-unit interval reduced mapped native text by
128 KiB each for kernel and status compared with the 256-unit interval.
Mapped text remained 17.24% larger for kernel and 16.67% larger for status
than at #885. Dedicated-hardware performance qualification is deferred.
Production throughput and tail latency remain unmeasured for this profile.

## Terminal fuel and Process ownership

`Proc::terminal_fuel()` exposes the disposition of the invocation's last
installation. Exact amounts, lower bounds and missing evidence have different
effects on accounting.

| Disposition | Meaning |
| --- | --- |
| `Exact(n)` | A synchronized sample identifies the same installation with no intervening guest execution. Debit the applicable ledgers and record the exact spend. |
| `LowerBound(n)` | A published balance proves at least this much spend. Debit the minimum and discard residual execution authority. Exact metrics and inspector receipts exclude this amount. |
| `Unavailable` | The recorded installation has no usable balance. Discard it without assigning a numeric charge. |
| `NoLiveGrant` | The invocation has no live installation to retire. Earlier exact debits remain recorded. |

Ordinary return spills the compiled function's fuel counter. The component can
publish a root result earlier through `task.return`, while the raw Wasm
activation can still execute, suspend or trap. Wetware observes raw entries
and returns across the invocation, including startup and generated adapters. It
accepts an ordinary terminal sample only when both the event loop and typed
call succeed and the sole raw activation returned. A returned WIT error value
can satisfy the same conditions. The selected result keeps its meaning.

A direct typed WASI exit or a suspended Store-retaining refill callback can
also supply an exact sample. Finalization requires a positive published
balance that matches the sample for the live installation. Replacement or
possible guest reentry invalidates the sample.

A parked or additional raw activation disqualifies the ordinary return
witness. A trap can skip the final spill. Cancellation can occur inside the
engine yield before the refill callback starts. Without a stronger witness,
the owner retires the entire installation as a lower bound or unavailable.
Earlier exact retirements remain exact. No part of an uncertain installation
enters the exact metric. The compiler checkpoint interval places no bound on
unpublished terminal work at an implicit trap.

A selected WASI exit or guest error keeps its outcome when the final debit
depletes a ledger. A successful command with only epoch excess publishes its
outcome immediately. A P3 result receiver owns observation of its task.
Dropping the receiver leaves the Process in control of the shared grant.
The owner closes native effect admission before destroying the Store, without
running residual guest work. Native cleanup determines when `Process.wait`
can certify exit.

## Applied decision metrics

`ww_fuel_decisions_total{policy,decision}` has six Host-lifetime series.
A Store with two unbounded dimensions maps to `scheduled`. Any finite
dimension maps to `oneshot`, including a finite lifetime of zero.
`ww_fuel_decisions_by_limits_total{limits,decision}` splits the same decisions
into 12 series. The `limits` values identify the effective finite ceilings
after derivation and legacy spawn normalization.

| `limits` | Lifetime | Per epoch | Legacy `policy` |
| --- | --- | --- | --- |
| `none` | unbounded | unbounded | `scheduled` |
| `lifetime` | finite | unbounded | `oneshot` |
| `epoch` | unbounded | finite | `oneshot` |
| `both` | finite | finite | `oneshot` |

Use `limits=~"lifetime|both"` to select Stores with finite lifetime authority.

The `grant` decision counts successful installations. Intermediate rearming
installs no new grant. The `suspend` decision counts a real epoch wait once,
across repeated polls. The `exhausted` decision counts the terminal
lifetime-exhaustion error. Each family exposes all its series at startup.
Derivation alone increments no counter.

## Settled fuel consumption metrics

`ww_fuel_settled_units_total{policy}` has two Host-lifetime series.
`ww_fuel_settled_units_by_limits_total{limits}` splits the same physical spend
into the four shapes above. The Host records each amount once. The exporter
samples each exact counter once per scrape, then adds the finite buckets
modulo 2^64 for the legacy `oneshot` series. The same projection applies
to each decision. Query one metric family for each quantity.

Each Store accumulates exact physical spend locally. It publishes pending
amounts after 256 exact settlements, when opening an epoch, before suspension
or exhaustion, on invocation finalization and when its writer drops. A scrape
can lag by up to 255 settlements per live Store, for an unbounded time if
the Store is idle. Counter reads use independent atomic loads.

The metric includes measured reserve excess. It excludes unspent grants,
terminal lower bounds and unavailable charge. Use a [fuel inspector](fuel-inspector.md)
to examine one Store's ledgers, physical balance and most recent exact
settlement.

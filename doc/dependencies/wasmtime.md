# Wasmtime dependency patch

Wetware pins the Wasmtime and WASI 48.0.11 family to
[`07f22883c4acbdbbb406f720a0b7f479fbfb25fd`](https://github.com/wetware/wasmtime/pull/5).
On 2026-12-06 the highest published upstream 48 LTS patch was
[`v48.0.11`](https://github.com/bytecodealliance/wasmtime/releases/tag/v48.0.11),
commit `4a166e807614dfd4fd21a7deff9b53983e1b7651`. Its December 4 release
includes the fixes required by [#974](https://github.com/wetware/ww/issues/974).
The fork integrates that tag with the exact source used by Wetware
`32d09fd80e60a228775ba57abf9398cc8c5598df`, fork
`9db1906791e6e270ded613803949861330d2c179`. Both fork inputs are ancestors of
the new fork. Root and standalone fuzz select Cranelift 0.135.11 and
`wasmparser` 0.254.2. The independent guest workspaces do not link Wasmtime.

See the [advisory and build applicability matrix](wasmtime-48-advisories.md)
and [consumer qualification](wasmtime-48-qualification.md).

## Fork patch inventory

| Original fork commits | Disposition on 48.0.11 |
| --- | --- |
| `41e8f1925e`, `a05268b1ba`, `31a89a8525` | Retain native operation ownership, completed P2 stream settlement and portable lifecycle tests. Operations call upstream's patched filesystem primitives. |
| `fe367749da`, `96e45d8b02` | The later descriptor factory backport supersedes the earlier native handle wrapper. Descriptors retain backing generations and admit operations individually. |
| `71c9703a95`, `9db1906791` | Retain queued P3 stream cancellation, entered native operation settlement and the lifetime-only owner lint rationale. |
| `f62d9dbc5c` | Retain fuel save and reload across epoch callbacks. |
| `b2ebd041e6`, `c8aa8dc0d0`, `682425b8fb` | Retain opt-in flat-cost sparse checkpoints, continuation checks, engine compatibility keys and metered/unmetered tests. Upstream now handles call-ref and exception fuel publication and reload in all fuel profiles. The sparse profile checks its balance after the upstream reload. Upstream disables LICM when fuel is enabled. |
| `f0fef3efba` | Retain the asynchronous positive-refill hook and its tests. |
| `45c8aba02d`, `8abc2b86c9` | Keep CI branch coverage including the prior pinned branch. Use upstream's cargo-fuzz 0.13.2 workflow in place of the old stable-first install workaround for 0.13.1. |

## Runtime contracts

Update `WASMTIME_ARTIFACT_VERSION` in `crates/cell/src/engine.rs` with each fork pin.
The Cell engine uses this version to reject artifacts from older engines.

Wasmtime calls the positive-refill hook after its configured yield and before
returning to the guest. The callback retains exclusive Store access and sees
the published fuel balance. The embedder can replace the grant or wait for
authority. Dropping a pending callback leaves settlement with the execution
owner. See [Cell fuel scheduling](../designs/fuel-scheduling.md) for the
separate outer-poll and terminal publication witnesses.

The backport separates backing-content retention from operation admission:

- Each descriptor retains its attached operation factory. Wetware captures the
  actual `StagedContentLease` and the descriptor's `CellResources`/`FsScope` in
  that factory. Idle descriptors retain their generation without active admission.
- Both the direct factory and the factory installed by `open_read_only_path`
  pass `NativeFsLease` to `FilesystemOperation::with_stream_owner`. Wasmtime
  calls that lease to accept a native chunk against its initiating root and to
  report a late error. `FilesystemOperation::new` wraps its argument in
  `LifetimeOnly`, which would hide those callbacks even if the argument held
  the correct admission receipt.
- A materialized descriptor's operation also holds its `StagedContentLease`.
  Generation backing and capacity drop before the final root work receipt.
  Secondary operands retain their complete descriptors without a second admission.
- Custom opens return a native-first `PreparedDescriptor` containing the native
  descriptor and a temporary `WasiFilesystemCtx`. Installation calls
  `push_descriptor` inside `FsResultEnvelope::install`. The temporary context
  drops after installation; abandoned or rejected results dispose native state
  before backing ownership. No long-lived context accumulates generation leases.
- Children and streams inherit the descriptor's factory. Replacing the context
  hook does not change factories on existing descriptors. Shared admission state
  still permits later rejection. Custom descriptors must use `push_descriptor`;
  bare `ResourceTable::push` does not attach a factory.

`FilesystemHandle` is removed. Native fields are `Arc<std::fs::File>` again.
Native extraction no longer retains external backing ownership automatically.
A supported escaping duplicate must pair its native file with an unchanged
attached `Descriptor` or an explicit generation lease, declared after the native
field so native state drops first. Wetware's preserving-duplicate regression uses
this pair. Locally borrowed native reads keep their source descriptor alive.
Arbitrary raw OS-handle duplication remains outside the ownership contract.

`FilesystemOperation` still carries `LogicalIoPermit`,
`ForegroundProducerPermit`, and `FsWorkToken`. Rejection remains P1 `again`, P2
`would-block`, and P3 `busy`; `is-same-object` preserves typed rejection as a trap.
Completed inert results release admission after native work ends; resource results
retain ownership through installation or disposal. Terminal streams can retain
backing content while their native descriptor remains live, without retaining
active admission.

P3 file-stream chunks order native entry against the initiating filesystem root.
Stream destruction aborts a queued read, write, or append and releases its
admission before Tokio dequeues the captured closure. A chunk that entered native
execution retains its admission through actual completion, terminal delivery, and
late failure reporting. Ordinary stream teardown remains distinct from root
closure. Closing one root does not cancel a sibling root.

All three crates are patched to the same revision so Wasmtime types and WASI
I/O resources resolve from one coherent source graph. The standalone `fuzz`
workspace repeats the same three patches because it does not inherit the root
workspace patch table.

## Validation and removal

In the dependency checkout, run the filesystem lifecycle tests:

```sh
cargo test -p wasmtime-wasi filesystem::
cargo test -p wasmtime-wasi p3::filesystem::
```

In Wetware, verify source provenance and the host build:

```sh
cargo tree --workspace --target all | rg 'wasmtime(-wasi|-wasi-io)? v48\.0\.11'
cargo check -p cell --locked
cargo check -p ww --locked
```

Replace this pin only after an upstream release exposes equivalent scheduler and filesystem lifecycle
semantics and passes the native P3 lifetime, rejection, resource-table failure,
and completed-unpolled P2 regressions. Update the three patch entries in both
`Cargo.toml` and `fuzz/Cargo.toml`, both `Cargo.lock` and `fuzz/Cargo.lock`, and
this document together.

## Consumer qualification boundary

The consumer regressions cover actual shared-generation child inheritance,
explicit preserving native duplication, abandoned prepared results, table-full
installation, independent-generation cleanup, admission and cancellation.
The native-P3 fixture exercises the production interceptor with isolated staging.
Its single-worker schedule covers unpolled and queued read, write, and append
teardown. The test retains the unlinked native file through cleanup, releases the
worker, drains the queue, and verifies that no backend effect appears afterward.
Wasmtime's private worker gate separately covers entered native execution, late
success and failure, status loss, and operation release.

The shared-generation P3 regression opens an image file and keeps the Store
alive while a queued read reaches the closed root. For accepted reads it closes
the root immediately after the entry decision, then holds terminal settlement
across Store destruction and eviction. The error case observes the root's
recorded failure while the native operation still holds its receipt.

## 48.0.11 fuel and artifact qualification

The candidate keeps a desired quantum of 1,000,000, an outer allowance of
10,000, a sparse checkpoint interval of 1,024 and a physical reserve of 1,024.
On a covered path, the outer allowance plus at most 1,023 units of checkpoint
debt bounds one outer poll at 11,023 charged units. The bound measures guest
fuel. Native execution time and time spent waiting have separate budgets.

On ARM64 macOS, the Cell library suite passed 398 tests. The guest result-lowering
test polled the same pending call before renewing each of six exhausted epochs.
Both the uninterrupted and suspended runs returned identical bytes and charged
50,032 units. Lifetime exhaustion remained terminal across epoch grants. The
100,000 ready-import run recorded a maximum per-poll upper bound of 10,022.
Two P3 siblings shared one ledger and charged 21,018 in total with either poll driver. Their per-poll upper bound peaked at 10,036.
Terminal tests retained exact settlement for witnessed returns, lower bounds
for uncertain traps and parked frames, unavailable balances on failed reads,
and the no-live-grant disposition. Uncertain residual authority was discarded.

The fork passed 57 fuel tests, 40 epoch interruption tests and the generated
component adapter regression. Its filesystem library suite passed 155 tests
with default features and 179 with P3. Standalone fuzz passed
`cargo check --manifest-path fuzz/Cargo.toml --locked --bins`.

A separate process compiled a module and component with the old fork and
populated a shared cache. The candidate rejected both serialized artifacts
with incompatible version 48, then compiled both inputs with zero cache hits
and two stores. Same-profile round trips succeeded. Changing the interval
from 1,024 to 256 rejected both serialized inputs. Both regenerated artifacts
recorded `enable_licm = false` and the full custom fork version. Upgrade incurs
cold compilation for previously cached code. Timing on dedicated hardware
remains with [#895](https://github.com/wetware/ww/issues/895).

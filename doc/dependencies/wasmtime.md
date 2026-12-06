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

## Upstream security review

R2 tracks Wasmtime 48 LTS. Upstream maintains each LTS for 24 months and
backports security fixes to supported lines. [48.0.0 shipped in August 2026](https://github.com/bytecodealliance/wasmtime/releases/tag/v48.0.0),
so its support window ends in August 2028. Before then, select a supported successor and qualify it against the retained patches above.
Record a release hold if the candidate still depends on an unsupported line.
See the [Wasmtime release and support policy](https://docs.wasmtime.dev/stability-release.html).

Louis Thibault owns Wasmtime advisory intake until a named runtime maintainer
accepts handoff. Start high/critical triage within one business day of notice.
Reconcile the advisory list weekly. The first review is due December 11, 2026
or before candidate selection, whichever comes first. The R2 release reviewer
reconciles the candidate evidence in #916.
[Intake decision](https://github.com/wetware/ww/issues/975#issuecomment-7457624221).

The intake owner subscribes to the Bytecode Alliance security announcement list
and watches Wasmtime releases. On each notice, compare the affected packages,
branches and fixes with both lockfiles. Each week, check the advisory index and
48.x releases for missed notices or revised advisories. Record the review date,
release tag and SHA, advisory IDs and update dates, reviewer, update decision,
and next review date. Escalate a missed review to the R2 release reviewer.
[Security announcements](https://groups.google.com/a/bytecodealliance.org/g/sec-announce),
[advisory index](https://github.com/bytecodealliance/wasmtime/security/advisories),
[release list](https://github.com/bytecodealliance/wasmtime/releases).

For each advisory, inspect the affected source, compiler backend, target,
enabled features and exposed host APIs at the candidate revision. Record the
upstream fix and evidence in the pinned tree. For a backport, compare the
changed behavior in both trees and record the reviewed fork source. For a
finding assessed as inapplicable, cite the candidate source or build
configuration that excludes the affected path. Keep missing evidence and
unknown applicability open. Recheck a disposition when its evidence changes.

An unresolved applicable high or critical finding holds R2. To request an
exception, leave the finding visible and record the advisory, exact candidate,
residual risk, mitigation, accountable owner, and expiry or recheck trigger in
the release review. Only an explicit maintainer disposition under #916 can
resolve that decision. A confirmed unresolved release-invariant violation
continues to hold R2. Unknown applicability also requires an explicit decision
before closeout. Keep sensitive details in private maintainer triage and link
the evidence from the release decision.
[R2 security gate](https://github.com/wetware/ww/issues/916).

For a fork update, verify the upstream tag and commit, inventory each retained
patch, update both workspaces together, and run the source check on the locked
revisions. Regenerate compiled artifacts with the candidate engine. Verify
rejection of incompatible serialized modules and caches, then run the affected
fuel/compiler, P3/component, native lifetime, isolation, boot and supported
target checks. Record the Wetware, fork and upstream SHAs with the results.
The release reviewer reconciles those results against the selected R2 candidate.
[R2 baseline and qualification scope](https://github.com/wetware/ww/issues/974).

Run the same check as the CI lockfile job with Python 3.11 or later:

```sh
python3 tests/test_wasmtime_security.py
python3 scripts/check_wasmtime_security.py
```

The check fetches the exact locked fork commit and the upstream commit in
[the advisory ledger](wasmtime-security.json). For an offline run, pass
`--source /path/to/wasmtime` with both Git commits available. To review a
sibling candidate, also pass `--root /path/to/ww-candidate` and
`--ledger doc/dependencies/wasmtime-security.json` from the check's workspace.
CI first resolves the committed manifests with `cargo metadata --locked`.

Each source comparison covers the files listed for that advisory. A changed
file needs review even when the candidate descends from the fix. For a reviewed
equivalent implementation, record the reviewer, reasoning and Git blob IDs for
all listed paths. A changed blob invalidates the backport evidence. Registry
dependency fixes also require evidence for the resolved package and dependency
edges in both lockfiles. The command exits nonzero for unknown or unresolved
findings. A #916 disposition belongs in the candidate review and leaves the
check result visible. New advisories require an intake review and a ledger edit.

### R2 candidate evidence, 2026-12-06

Wetware merged #977 at `46ff91dc66ace1c4b79423a7c0a0b6b8ceaf9d2f`.
The root and standalone fuzz lockfiles each resolved 30 fork packages to
`07f22883c4acbdbbb406f720a0b7f479fbfb25fd`. The source check compared
the fork with upstream v48.0.11 (`4a166e807614dfd4fd21a7deff9b53983e1b7651`).
Of 62 advisories listed after v48.0.1, 40 matched upstream source and 10 matched reviewed fork files.
The remaining 12 affected `wasmtime-wasi-http`, absent from both lockfiles.
The check also compared the upstream release notes with the ledger for missing IDs.

| Candidate input | SHA-256 |
| --- | --- |
| `Cargo.lock` | `b313fe5145094f4134060266ee9505cda145972678a60263434e0317dc2f2eac` |
| `fuzz/Cargo.lock` | `dfd577848ec70c87b8ece950630c6c700893384804fce940e965a773505043c6` |

The same check rejected the lockfiles at Wetware
`32d09fd80e60a228775ba57abf9398cc8c5598df` with 50 unresolved findings.
Consumer and artifact qualification remain with #974. Rerun admission on
the selected Wetware revision before recording the final #916 disposition.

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

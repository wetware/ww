# Wasmtime dependency patch

Wetware pins `wasmtime`, `wasmtime-wasi`, and `wasmtime-wasi-io` 48.0.1 from
[wetware/wasmtime](https://github.com/wetware/wasmtime) at
`9db1906791e6e270ded613803949861330d2c179`. This revision includes the descriptor-factory
backport at `96e45d8b025aac7a5aea5aa505bd73826996919d`, synchronized fuel in the
Cranelift epoch slow path, the opt-in sparse fuel checkpoint profile, and
`Store::fuel_refill_hook_async` for synchronized positive-refill settlement.
The Cell engine enables the sparse profile with flat operator prices.
Wasmtime includes the profile version and interval in compiled-code compatibility checks.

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
cargo tree --workspace --target all | rg 'wasmtime(-wasi|-wasi-io)? v48\.0\.1'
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

## Upstream security review

R2 tracks Wasmtime 48 LTS. Upstream maintains each LTS for 24 months and
backports security fixes to supported lines. [48.0.0 shipped in August 2026](https://github.com/bytecodealliance/wasmtime/releases/tag/v48.0.0),
so its support window ends in August 2028. Before then, select a supported successor and qualify it against the retained patches above.
Record a release hold if the candidate still depends on an unsupported line.
See the [Wasmtime release and support policy](https://docs.wasmtime.dev/stability-release.html).

**Owner and response target proposed for Louis's decision.** Louis Thibault
would own upstream intake until he names a runtime maintainer who accepts it.
The R2 release reviewer would reconcile the candidate evidence in #916.
The proposed target is to start high/critical triage within one business day of
notice and review other new or revised advisories weekly. The next proposed
review is 2026-12-11, or earlier on a security release or before candidate selection.
Confirm the named owner, subscription and next review in #975 before closeout.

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

The source check accepted #974's candidate
`07f22883c4acbdbbb406f720a0b7f479fbfb25fd` against upstream
`4a166e807614dfd4fd21a7deff9b53983e1b7651` (v48.0.11). Both lockfiles at Wetware
`11868df30b3ab47ab7f5c24b6848c43f089289f8` resolved 30 fork packages each
to that commit. Of 62 advisories listed
after v48.0.1, 40 matched upstream source and 10 matched reviewed fork files.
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

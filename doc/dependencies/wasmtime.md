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

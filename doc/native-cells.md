# Prepared Native Cells

This opt-in path runs a trusted, operator-approved Linux ARM64 command.
Stock `ww boot` registers Wasm execution only. Building with `native-cells`
does not provision an image, install a launcher or authorize a login.
A trusted Host embedder supplies a prepared allocation and selects a policy.
Use a matched Host, client and [execution generation](capabilities.md#execution-generation).

## Build boundaries

| Purpose | Command or component |
|---|---|
| Default Host and CLI | `cargo build --locked -p ww` |
| Linux or macOS Host library and CLI | `cargo build --locked -p ww --features native-cells` |
| Offline image verification and preparation | [native-oci](../crates/native-oci/README.md) |
| Separate registry client | `cargo test --locked -p native-oci --features registry` |
| Linux ARM64 supervisor and adapter | `cargo build --locked --release --manifest-path crates/native-supervisor/runtime/Cargo.toml --bins` on a provisioned builder |
| Apple silicon launcher, kernel, guest and verification | [native-macos](../crates/native-macos/README.md) |

The standalone Linux build needs libseccomp and the pinned Youki source.
Build the static musl pair separately for guest use. The normal Host build
does not resolve the runtime workspace. Keep guest assets outside the Host
binary and ordinary installation. Other client platforms retain the
unsupported-container refusal. No x86 workload translation is available.

## Trusted operator flow

1. Verify the approved OCI graph and prepare the original archive offline.
   Keep the top-level reference, selected manifest, configuration, archive
   size and hash, adapter and supervisor hashes under independent operator
   control. Protect the inputs and their ancestors throughout execution.
   Reject an unapproved store even if its descriptor describes an approved
   manifest. A future pull or IPFS delivery path must preserve this boundary.
2. On ARM64 Linux, run `ww doctor` for static checks of the current
   account and cgroup. For the actual delegated path, run
   `cargo run --locked -p native-supervisor --example prerequisites -- "$BASE"`
   as the lending account. Use an absolute path relative to the unified
   cgroup mount. Check subordinate mappings, namespace support and delegated
   CPU, memory and PID controllers. On Apple silicon use the
   [verified launcher check](../crates/native-macos/README.md#doctor).
   Refuse launch when prerequisites are missing.
3. Construct [`Job::fixed`](../src/native.rs) with the pinned image and
   adapter, absolute argv and all six resource values. Run on a Tokio
   LocalSet. On Linux, `Job::run_linux` validates the executable pins and
   keeps launch and reap on a blocking worker. For a separately supervised
   Linux endpoint use `run_supervised` and independently check child exit.
   On macOS, supply private RPC and control streams after the launcher's
   connected event to [`run_controlled`](../src/native/control.rs).
   Verify the launcher and embedded pair before connecting. The private
   image handshake cannot authenticate the executable that answered it.
4. In the transaction callback, clone the same `Allocation` into
   `ExecutionFactory::with_native_runtime`, `with_native_direct`, or both.
   Supply the factory as the registered policy's issuer to Terminal.
   A direct grant does not enable Runtime. Keep the callback alive through
   the authenticated operation. An allocation admits one active tree across
   grants and epochs. Never open a second allocation to bypass a reservation.
5. The policy checks the verified credential and requests an explicit scope
   or exact direct grant through [ExecutionIssuer](capabilities.md#execution-issuance-contract).
   For the CLI, export one Runtime or one direct `command.executor` with
   identity and spawn permission. Commit binds the administrative owner.
   No acquisition, build or materialization runs during login or load.
6. Invoke [`ww run --container`](cli.md) with the selected manifest digest.
   Omit command arguments to use the fixed command. The only other accepted
   argv is the complete approved command. The ordinary adapter withholds
   bootstrap access and rejects a caller Membrane or environment overrides.
   Retain Process through completion. Subprocesses share one private writable
   tree. Each new Cell starts fresh.

## Evidence and limits

Run the following checks without a VM or registry.

```sh
cargo test --locked -p ww --features native-cells --lib -- launcher::issuance native::
cargo test --locked -p ww --features native-cells --bin ww run_cmd::
cargo test --locked -p native-oci
```

The [Host fixture](../src/native/driver.rs) uses a disposable authenticated
Terminal. Its ordinary tests substitute a protocol peer. The ignored
`native_cell_linux_supervisor` test needs a separately guarded launcher,
pinned inputs and an independent teardown observer. See the
[guest protocol](../crates/native-macos/qualification/README.md).
The fixture permits additional test commands to probe lifecycle behavior.

A clean startup refusal permits reuse. After dispatch, release capacity only
on a successful private wait. Quarantine ambiguous startup, lost transport or
unconfirmed cleanup. A supervisor wait and an independent launcher exit are
separate observations. Exit 137 alone cannot distinguish explicit kill, OOM,
timeout or a program exit. Caller loss does not prove cancellation of each
pending stream operation or recovery of RPC accounting. Keep crash recovery,
disk quotas, aggregate pressure, untrusted isolation and authenticated asset
distribution outside the qualified scope. Never use these fixtures for
production admission.

# Prepared Native Cells

This opt-in path runs a trusted, operator-approved Linux ARM64 command.
By default, `ww boot` registers Wasm execution only. Building with `native-cells`
does not provision an image, install a launcher or authorize a login.
The operator can select a private profile at boot.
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

## Run one prepared profile

Use a disposable Host with its own identity, offline Kubo and an approved
Wasm FHS. Build the Host and CLI with `native-cells`. Use the matching
PID0 and owner-policy from the same source. Keep all private files outside
the application mounts. The operator must protect each path and its
ancestors throughout execution. A process with the same account can
replace files. Never accept pins supplied by the workload.

1. Prepare the original `linux/arm64` store offline. Put only `store.tar`
   in the store directory. Retain the approved repository and top-level
   digest, selected manifest and config digests, and SHA-256 of the archive.
2. Stage the platform inputs under a separate asset root. Verify the
   inventory, supervisor and adapter SHA-256 against independent approvals.
   On Linux use an ordinary account with existing subordinate ID mappings
   and delegated cgroup v2 controllers. On Apple silicon use a signed
   launcher and a guest boot set bound to the approved archive and binary
   pair. See [asset staging](../crates/native-macos/assets/README.md).
3. Create a private JSON file with mode `0600`. Use absolute paths.
   Create dedicated `state` and `cache` directories with mode `0700`.
   The operator selects this file on every foreground boot. Daemon
   registration rejects the option.

The following Linux example uses a fixed command. Replace the paths and
placeholders with independently approved values. Each bare hash uses 64
lowercase hex digits. A changed generation must pass execution-generation
compatibility checks before PID0 starts.

```json
{
  "route": "runtime",
  "reference": "docker.io/library/alpine@sha256:49340b346798875b5592e5d420241f2f9cfba5f47e62ebb1446a1b34734e898f",
  "manifest_digest": "sha256:e233f2058b0628266762f745a2c17e623b418e0090f47d223909d1f9a7d4367e",
  "config_digest": "sha256:062964a69725bb96611dae2ac911a5a1ab3f8d32fe6f096f267d77f09e55a99c",
  "archive_sha256": "c2fd2d92094a5bae298f9420c88b873a9318064faaa58948b1fa7517d703bc1c",
  "inventory_sha256": "<platform inventory hash>",
  "supervisor_sha256": "<supervisor hash>",
  "adapter_sha256": "<native-cell hash>",
  "argv": ["/bin/sh", "-ec", "cat; exit 23"],
  "limits": {
    "memory_bytes": 67108864,
    "pids_max": 16,
    "cpu_quota_micros": 50000,
    "cpu_period_micros": 100000,
    "nofile": 128,
    "wall_millis": 10000
  },
  "store": "/home/operator/.ww/native/alpine",
  "fhs": "/home/operator/.ww/native/assets/fhs",
  "cache": "/home/operator/.ww/native/cache",
  "state": "/home/operator/.ww/native/state",
  "cgroup_base": "/user.slice/user-1000.slice/user@1000.service"
}
```

On Linux, `cgroup_base` is relative to the unified mount with a leading
slash. Use the actual delegation for the Host account. On Apple silicon
replace `cgroup_base` with `domain`, the 64 lowercase hex digits of the
operator's [trust domain](../crates/native-macos/README.md). The Apple
silicon launcher supports at most 90,000 ms of workload time. Startup,
execution and teardown share a 140 s launcher deadline after preparation.

With a configured disposable HOME and loopback Kubo, run the following
commands in the lending account. Use a separate user scope for Linux
when the delegation requires one.

```sh
profile="$HOME/.ww/native/profile.json"
ww doctor --native-profile "$profile"
ww boot --native-profile "$profile" --fhs-root "$HOME/.ww/fhs" \
  --identity "$HOME/.ww/identity" --discover off \
  --listen /ip4/127.0.0.1/tcp/2025 --executor-threads 2
```

The profile check verifies the file, local assets and archive. It can
populate the private cache. It never launches a Cell. Linux checks static
prerequisites. Run the [functional checks](../crates/native-supervisor/README.md)
before lending. The supervisor checks actual limits during launch.

From another terminal with the disposable owner's credential, run

```sh
printf 'hello\n' | ww run --port 2025 --container \
  docker.io/library/alpine@sha256:e233f2058b0628266762f745a2c17e623b418e0090f47d223909d1f9a7d4367e
```

Expect `hello` and exit 23. The operand selects the manifest. The Host
uses the top-level `reference` for the private image check. Omit arguments
or repeat the complete approved argv. The Host rejects overrides to
the environment and caller-provided Membranes. Keep commands and their
input trusted. A fixed interpreter command can itself execute arbitrary
input.

### Policy and lifetime

The effective FHS selects the trusted kernel and authorization policy.
Host configuration establishes the maximum available native execution
authority. The active authorization policy distributes authority within that
ceiling. Native profiles do not pin kernel or policy digests. Operators
requiring immutable kernel or policy versions can pin their FHS inputs, for
example with an explicit root selection or targeted overlay.

PID0 receives only the route and binary manifest CID encoded in hex.
It requests that exact image through registration and passes the selection
to the authorization policy. The owner policy checks the verified login key
before issuing any execution capability. A replacement policy can decline
the grant. Never approve a policy that delegates more than intended.

| Route | Owner session |
| --- | --- |
| `runtime` | A Runtime with the offered Wasm rights and the selected container. The ordinary owner policy retains Wasm and Glia execution. |
| `direct` | A repeatable image-bound `command.executor`. The session omits Runtime. |
| `once` | The same direct designation with one dispatch shared across aliases and descendants. Each new login can receive a new grant. |

A generation-specific development binding retains its Wasm-only ceiling
and withholds native authority. A login, load or identity query starts
no launcher. Each authorized spawn
uses a fresh supervisor or guest and a fresh writable tree. Subprocesses
share that tree. One Host reservation spans all logins and epochs.
The private wait and successful launcher teardown both precede public
wait success. Read output concurrently. After private exit the Host
allows five seconds to drain into bounded public buffers. A reader can
receive an incomplete-output error even when teardown succeeded.

The Host writes asynchronous `host-*.json` receipts in `state`. On Linux,
the supervisor detail holds the raw datagram in hex. On macOS, the
matching `console-*.log` contains raw guest bytes. Protect these files,
treat their contents as untrusted and inspect output separately. Missing
records leave diagnostic evidence incomplete. Records never release
capacity. A failed cleanup quarantines the slot. Stop further launches,
check for remaining processes, cgroups and state independently, and
resolve uncertain teardown before restarting. A restarted Host refuses to
load a profile whose `state` directory contains any `.guest-*` macOS staging
tree or a non-empty `cell-*` Linux execution tree. An empty `cell-*` directory
from a failed preflight does not block restart. Omit `--native-profile`
to boot with default Wasm-only issuance.

#### Restricted lending through a replacement policy

The personal owner policy admits only the Host key. To lend one prepared
workload to another user, select a trusted replacement policy at
`/boot/auth.wasm` in the effective FHS. The active policy receives the
verified login key and the same private `ExecutionIssuer` as the owner policy.
The Host keeps responsibility for the operator profile route, exact manifest,
platform, resource ceiling and single-use flag.

PID0 forwards `WW_NATIVE_PROFILE=<route>:<manifest-hex>` to the policy Cell.
The route is `runtime`, `direct` or `once`; the manifest hex identifies the
prepared image. The policy must request that exact manifest with platform
`linux/arm64`:

- On the `runtime` route, request a Runtime scope with `containers.only[1]`
  for the selected manifest. Omit `wasm` to give the user no Wasm authority.
  The Host refuses another manifest, acquisition and any load outside the
  issued scope.
- On the `direct` or `once` route, request an `ExecutionIssuer` container
  Executor and export it as `command.executor` in the session. The session
  omits Runtime. The Host refuses `acquire = true` and another manifest. The
  operator profile enforces one dispatch for `once` across aliases and
  descendants.

A policy can return that grant to one user and omit it from another user's
session. Two users can receive separate restricted grants, such as one
container-only Runtime and one Wasm-only Runtime. The Host binds each grant
to the committed `UserId` at login; an epoch change retires all issued
grants. Keep the issuer and policy state out of the returned session, and
never approve a replacement policy that delegates more authority than
intended. The `native::lending_tests` tests cover direct and runtime
restricted lending, denial and retirement.

## Embedding the same backend


1. Verify the approved OCI graph and prepare the original archive offline.
   Keep the top-level reference, selected manifest, configuration, archive
   size and hash, adapter and supervisor hashes under independent operator
   control. Protect the inputs and their ancestors throughout execution.
   Reject an unapproved store even if its descriptor describes an approved
   manifest. Local `ww pull --container` acquisition from a registry or
   Kubo-hosted UnixFS OCI layout writes only a verified layout under
   `~/.ww/oci`; it preserves exact compressed layer blobs and does not prepare
   a store or change this approval. Remote `ww pull --host` uses the
   independently granted `ContainerStore` session capability and the Host's
   shared content-deduplicated OCI cache; acquisition operates within the Host's
   configured boundaries, is attributed to the committed `UserId`, and does not
   prepare or execute an image. Granular registry/repository restrictions,
   cache capacity/concurrency/eviction policy and per-user quotas/bandwidth are
   outside this acquisition slice. Existing prepared execution remains available
   without `ContainerStore` authority. Runtime preparation of authorized images
   on demand, prepared-result caching under resource limits and transparent
   `ww run` acquisition remain a separate execution-integration slice; see
   [ContainerStore boundaries](designs/container-store.md).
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
   No acquisition, build or materialization runs during login. The current
   acquisition slice does not lazily prepare on load; Runtime preparation of
   authorized images on demand is a separate execution-integration slice.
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
after private wait and confirmed launcher shutdown. Quarantine ambiguous startup, lost transport or
unconfirmed cleanup. A supervisor wait and an independent launcher exit are
separate observations. Exit 137 alone cannot distinguish explicit kill, OOM,
timeout or a program exit. Caller loss does not prove cancellation of each
pending stream operation or recovery of RPC accounting. Keep crash recovery,
disk quotas, aggregate pressure, untrusted isolation and authenticated asset
distribution outside the qualified scope. Never use these fixtures for
production admission.

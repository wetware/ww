# WASM Guest API Reference

This document specifies the host-guest interface for Wetware WASM components.
A first-party guest is a native WASI P3 component (`wasm32-wasip3`). Standard
WASI interfaces provide process I/O. A capability-granted transport provides
the process-local Cap'n Proto connection.

## Component Model

Guests export `wasi:cli/run@0.3.0`. The host instantiates the component and
calls the generated async `run` task through `Store::run_concurrent`.

**Target triple**: `wasm32-wasip3`

**Required export**:

| Export | Signature | Description |
|--------|-----------|-------------|
| `wasi:cli/run@0.3.0#run` | `() -> result` | Entry task. Called by `Proc` to start the guest. |

## WASI Host Functions

The production linker composes these P3 packages explicitly:

| Package | Purpose |
|---|---|
| `wasi:cli@0.3.x` | arguments, environment, exit, stdio, and terminal queries |
| `wasi:clocks@0.3.x` | monotonic and wall clocks plus async waits |
| `wasi:filesystem@0.3.x` | preopens, descriptors, and filesystem types |
| `wasi:random@0.3.x` | secure and insecure random data required by Rust guests |

The production linker does not register `wasi:sockets`. The artifact check
also rejects socket imports. A component receives no ambient dial or listen
authority.

The host supplies explicit stdin, stdout, and stderr streams. PID0 can receive
terminal-backed stdin. Byte and HTTP handlers use stdin and stdout for their
application protocol. The process-local RPC session does not use stdio.

An image-backed Cell reads its `CidTree`-backed image root through WASI. An
explicit `/ipfs/<cid>/...` path is readable only when the execution context
supplies the applicable root or cache wiring. Each process receives a private
ephemeral writable `/tmp`. The guest VFS has no `/ipns` or `/ipld` namespace
resolver.

## Custom Interfaces

### wetware:transport/connection@0.2.0

This interface grants one ordered bidirectional byte connection for Cap'n
Proto RPC.

| Function | Signature | Description |
|---|---|---|
| `open` | `(outgoing: stream<u8>) -> (incoming: stream<u8>, completion: future<result>)` | Exchange P3 stream resources once. |

The host backs each direction with an independent bounded 64 KiB buffer. Guest
write completion waits for the underlying host flush. Dropping one direction
preserves an orderly half-close. A second `open` reports
`connection already opened`.

The interface contains no address selection or socket operation. Possession of
the grant is the authority to use this one connection.

### wetware:routing/key@0.1.0 (optional)

This pure host import derives the canonical provider-routing CID for caller
supplied bytes.

| Function | Signature | Description |
|----------|-----------|-------------|
| `derive` | `(data: list<u8>) -> string` | Return canonical CIDv1/raw/BLAKE3-256 text. |

The algorithm uses BLAKE3-256, multihash code `0x1e`, and raw codec `0x55`.
The import grants no object-capability authority. A component must declare the
`wetware:routing/key@0.1.0` import to receive its bindings. Components that do
not declare it instantiate normally. The Rust wrapper crate is `routing-key`.

### wetware:kernel-runtime/boot@2.0.0 (PID0 export)

```wit
record boot-error {
    code: u32,
    message: string,
}

initialize: async func() -> result<_, boot-error>;
```

The Host requires this exact interface version before instantiation. PID0 opens
its RPC connection, obtains the root graft, and installs configured services
before returning `ok`. The Host atomically checks the graft against the current
epoch and commits readiness before calling `wasi:cli/run`. The 30-second startup
deadline covers fuel admission, instantiation, setup, and the commit. A typed
error, a trap, or a stale graft ends startup before command entry. The Host
prints the returned code and up to 256 escaped message characters.

## Cap'n Proto RPC (over wetware:transport)

Once the guest opens `wetware:transport`, it bootstraps a Cap'n Proto RPC
session over the P3 streams. PID0 and ordinary children both bootstrap a
**Membrane**. The object reference determines the available authority.

### Connection Setup

1. Guest creates the outgoing P3 stream pair.
2. Guest calls `connection.open()` once and receives the incoming stream.
3. Guest adapts both streams for `VatNetwork`.
4. Guest creates `RpcSystem::new(network, bootstrap_export)`.
5. Guest bootstraps the host-provided `Membrane` capability with
   `rpc_system.bootstrap(Side::Server)`.
6. Guest optionally exports its own bootstrap capability with `system::serve`.

### Guest Entry Points

The `system` crate (`std/system`) provides these entry points, which handle
connection setup automatically:

| Function | Signature | Description |
|----------|-----------|-------------|
| `system::run` | `(f: FnOnce(C) -> Future) -> Future<Result<(), Error>>` | Bootstrap the host and select `RpcSystem` with the application Future. |
| `system::serve` | `(bootstrap: Client, f: FnOnce(C) -> Future) -> Future<Result<(), Error>>` | Run the session and export one guest bootstrap capability. |

### Membrane graft

`Membrane.graft()` returns multiple named fields directly. `peerId` is required
and non-empty in every successful result. Capability fields are nullable.
`Network` and `Routing` are structs of nullable capability references.
`network.stream`, `network.vat`, and `network.http` are Cap'n Proto groups.

| Field | Type | Description |
|-------------|-----------|-------------|
| `peerId` | `Data` | Stable copied node identity metadata. |
| `stat` | `system_capnp::stat` | Snapshot listen addresses and connected-peer count. |
| `network` | `system_capnp::network` | Grouped stream, vat, and HTTP authority. |
| `routing` | `system_capnp::routing` | Nullable Finder and Announcer references. |
| `runtime` | `system_capnp::runtime` | Load WASM binaries and obtain Executors. |
| `authority` | `auth_capnp::authority` | Construct a policy-bound `Terminal` over an explicit capability. |
| `identity` | `auth_capnp::identity` | Host-side signing. |
| `extras` | `List(system_capnp::export)` | Application-defined named capabilities. |
| `commandPath` | `List(CommandDirectory)` | Ordered UnixFS directory CIDs in canonical binary form in `CommandDirectory.bytes`. Defaults to empty. |

The native `authority::command_path` and guest `system::command_path` readers
accept at most 128 entries. Each entry must be a canonical CIDv0 or CIDv1
DAG-PB locator with SHA2-256. The readers and writers reject the entire list
on error and preserve order and duplicates on success. Verifying the UnixFS
directory kind requires reading the block. A parent can use
`system::set_command_path` to disclose a selection on a child grant.
Children receive no implicit search path. These locators grant no retrieval
or execution authority and do not set a process environment variable.

An ordinary child calls `graft()` on the `Membrane` selected by its parent.
Repeated calls cannot add authority. A parent passes one `Membrane` to
`Executor.spawn()`, `StreamListener.listen()`, or `HttpListener.listen()`.

Cells perform supported content reads through WASI filesystem path I/O. The
image root resolves through its `CidTree`. An explicit `/ipfs/<cid>/...` path
resolves only when the execution context supplies the applicable root or cache
wiring. The guest VFS does not resolve `/ipns/...` or `/ipld/...` namespaces.
Host-internal Kubo operations and provider routing remain separate from guest
content reads. `routing.finder` and `routing.announcer` exchange provider
records; they do not read content bytes.

For image paths, the Host captures the root CID on the WASI directory descriptor.
The Host reads each directory's DAG-PB block by CID and verifies its SHA-256
digest before decoding UnixFS links. The in-memory cache holds verified listings.
A disk cache hit repeats block verification. The Host checks a staged directory's
names, types, and file sizes before issuing its descriptor. For image files and
explicit `/ipfs/<cid>/...` files, the Host verifies the named directory edges and
selected file DAG, then assembles its bytes before cache publication or read-only
descriptor issuance. A block mismatch fails the operation without publishing the
staged file. A later valid response can retry the read.

Image paths allow 128 components and up to 16 symlink expansions. Each listing
allows 4,096 links and 64 MiB of metadata, with a 1 MiB limit per block.
File assembly uses the Composer DAG traversal limits and caps output at 64 MiB.

When a Cell's filesystem root closes, the Host cancels that Cell's pending
Kubo file reads. The Host settles accepted writes before removing private
staging files. A file can still publish if the Host accepted its final rename
before the root closed. Other Cells and Host callers can complete their own
requests for the same CID.

Host-derived capabilities retain their **epoch guards** and become invalid when
the host advances its epoch. Repeated graft calls return the same authority
surface; fresh authority requires explicit ancestor re-delegation
or child respawn. Non-host grants keep their own normal lifetime semantics.

`routing.finder` and `routing.announcer` are independently delegable. The
optional routing-key WIT import is not part of `Membrane.graft()` or
application-defined `extras` list.

## Cap'n Proto RPC (system.capnp)

Full interface reference for the capabilities available to guests.

### Membrane, Stat, Network, and Routing

| Interface or value | Signature or shape | Description |
|--------|-----------|-------------|
| `Membrane.graft` | `() -> (peerId, stat, network, routing, runtime, authority, identity, extras, commandPath)` | Return metadata and authority held by one Membrane server. |
| `Stat.snapshot` | `() -> (stat: NodeStat)` | Return current listen addresses and connected-peer count without peer records. |
| `Network` | `stream`, `vat`, and `http` groups | Hold nullable listener and dialer references. |
| `Routing` | `finder`, `announcer` | Hold independently nullable provider-routing references. |

### Provider routing (`routing.capnp`)

| Interface | Method | Signature | Description |
|-----------|--------|-----------|-------------|
| `Finder` | `findProviders` | `(key: Text, count: UInt32, sink: ProviderSink) -> ()` | Deliver at most `count` unique WAN/LAN provider PeerIDs through a single-slot handoff. The swarm selects and retains at most `min(count, 16)` results. `count == 0` starts no query. A per-request token stops remaining work after sink failure, epoch expiry, or the 30-second deadline. The deadline also includes command admission. |
| `Announcer` | `provide` | `(key: Text) -> ()` | Announce the Wetware host PeerID on WAN and LAN. Local registration and republication stop after the final owner epoch ends. |

`Routing` is a struct, not a capability-vending interface. Guests have no
provider-routing methods for IPNS resolution or publication, persistent
UnixFS mutation, or CID derivation.

### Runtime

`system::system_capnp::runtime` and `authority::system_capnp::runtime`
share the [wire contract](../../capnp/system.capnp). Rebuild clients and
services for the [same execution generation](../capabilities.md#execution-generation).
Use the generated interface IDs in method allowlists.

| Method | Signature | Permission |
|---|---|---|
| `load @0` | `(executable: Executable) -> (executor: Executor, outcome: LoadOutcome)` | Load an authorized component or a prepared container and return a bound Executor on success. |
| `withLimits @1` | `(limits: ResourceLimits, scope: ExecutionScope) -> (runtime: Runtime)` | Derive a narrower Runtime. Loading alone grants no permission to derive. |
| `pull @2` | `(source: PullSource) -> (acquisition: Acquisition)` | Acquire and verify content within the grant's source permissions. |

Omitting `scope` inherits the parent scope. In a supplied scope, omitted
selections and false acquisition flags drop those rights. `wasm.any` retains
the parent's selection. `wasm.only` accepts 1–128 distinct, authorized
executable CIDs. An empty effective scope or an unauthorized request fails.

`ExecutionScope` describes the rights that `AuthPolicy` requests from
`ExecutionIssuer.runtime` and that `Runtime.withLimits` can retain.
`availableRuntime` supplies the request template. The Host enforces the
private ceiling. Holding the descriptor conveys no authority.

`pull` accepts two `PullSource` arms. The corresponding `Acquisition` arm
returns verified identity data without an Executor.

| Source | Required scope | Result |
|---|---|---|
| `wasm` with `Executable.cid` or `Executable.unixfs` | `acquireWasm` and access to the source and final identity | `sourceFile` identifies the selected file. `executableCid` identifies its bytes as CIDv1/raw/BLAKE3-256. |
| `container` with `registry` text or an `ipfs` layout directory CID | `containers.any` and `acquireContainers` | `root` identifies the portable image. `image` identifies the selected manifest and platform. `reference` pins the root. `downloadedBytes` and `reusedBytes` report transfer accounting. |

Omit `ContainerSource.platform`. The target Host selects `linux/arm64`
and rejects a conflicting legacy value. `ContainerAcquisition.root @4`
contains the CIDv1/raw/SHA2-256 of the root OCI index or direct manifest.
Only a direct manifest has the same root and selected manifest CID.
The UnixFS directory CID identifies the layout separately.

Pulling a file verifies its bytes without testing whether it is a Wasm
component. Pulling an image leaves the approved execution profile unchanged.
Both operations require source rights on cache hits. Denial, missing content,
a directory in place of a file or failed verification rejects the pull RPC.
Only `load` returns `LoadOutcome`.

The Host handles each `Executable` arm as follows.

| `Executable` arm | Input |
|---|---|
| `bytecode` | Exact component bytes. |
| `cid` | A raw block or DAG-PB UnixFS object. |
| `unixfs` | A directory CID and a nonempty relative UTF-8 path. |
| `container` | Exact selected manifest CID and explicit `linux/arm64` within a [prepared grant](../native-cells.md). No acquisition or preparation during container load. |
| `containerRoot @4` | Portable OCI root CID. The prepared-only Host rejects this arm in `Runtime.load` and `ExecutionIssuer.executor`, even when the root is a known manifest. |

`CID` is a `Data` alias for one canonical binary CID. Preserve CIDv0 and CIDv1
without converting between versions. Reject trailing bytes. Split paths
on `/` and reject empty, dot and parent components and ASCII controls.
Match names literally. The native `cell::executable::Executable` reader
limits paths to 16 KiB and 128 components and bytecode to 8 MiB.
The loader never selects a Host path, resolves IPNS or appends `main.wasm`.

Supplied bytes require no acquisition permission. For a locator, the Host
checks source rights before any provider or cache lookup. `acquireWasm` can
retain existing rights only. An allowed raw BLAKE3 identity does not authorize
UnixFS traversal, SHA-256 lookup, or disclosure of directories or missing
entries. The Host checks the final executable CID before compilation, cache
publication or handoff. A provider without a Kubo client rejects retrieval.

Each Wasm file pull or load acquires Host logical I/O and
foreground capacity without queuing. The provider verifies blocks on every
request, including Kubo cache hits. Standalone raw objects support SHA-256 and
BLAKE3-256 up to 8 MiB. UnixFS files use the [Composer v1](../composer-v1.md)
profile and must assemble to at most 8 MiB. A selected directory requires
verification of its own block and path, without fetching its descendants.

The provider bounds the call by the 15-minute transfer deadline. Kubo reads
also have a 30-second idle timeout. Cancellation or epoch retirement drops
the retrieval or compilation wait. Shared compilation can finish for other
callers. The compilation service reuses code by bytecode hash and engine.
Each grant retains its own Executors, administrative owner and fuel limits.

| `LoadOutcome` arm | Meaning |
|---|---|
| `loaded` | The provider sets `executor`. `executableCid` matches `Executor.executableCid()`. |
| `missing` | A verified directory lacks a requested path component. Only this result permits trying another search directory. |
| `directory` | The selected immutable directory CID. The caller chooses any entry point. |
| `invalid` | Uninitialized result. Reject the reply. |

For Wasm, `executableCid` identifies the component bytes with
CIDv1/raw/BLAKE3-256. Only file loads set `sourceFile`. Wasm loads
must omit `resolvedContainer`.

For containers, `resolvedContainer @5` reports the Host-selected manifest
CID and platform. The provider omits `sourceFile`. An exact `container`
binding reports the manifest CID as its public identity. Older providers
can omit the resolved field on this route. If present, both fields must
match the exact request.

For a future `containerRoot` binding, the public CID is the portable OCI
root. Require `resolvedContainer` even for a direct manifest. The Host
must verify the selected branch and check execution rights before binding.
Never retry a rejected portable load as a prepared load.

Unreachable roots, unavailable linked blocks, verification errors, exhausted
budgets, denials and compilation failures reject the RPC. Never infer absence
from an exception or an absent Executor. Reject unknown or inconsistent replies.

Callers can send `load.pipeline.get_executor().spawn_request()` before
awaiting the load promise. A rejected load or a result without an Executor
breaks the dependent call. Inspect the load result to distinguish those cases.
Callers that need to check identity before launch must wait for that check.

Retain the owning `Process` capability to keep a spawned process running.
Use `Process.kill()` to request termination and `Process.wait()` to observe cleanup.

### Executor

| Method | Signature | Description |
|--------|-----------|-------------|
| `spawn @0` | `(args: List(Text), env: List(Text), membrane: Membrane, pipeStderr: Bool = false) -> (process: Process, instanceId: CellInstanceId)` | Start one Cell using the bound executable and limits. |
| `executableCid @1` | `() -> (cid: CID)` | Return the binary executable identity described by `loaded`. |
| `withLimits @2` | `(limits: ResourceLimits, singleUse: Bool = false) -> (executor: Executor)` | Derive an Executor for the same executable under the existing guards. |

Grant each method separately. A spawn-only borrower needs a preselected
Executor from an authenticated, generation-specific service. Identity
inspection cannot establish acquisition, compilation or readiness.
To request stderr, set `pipeStderr` on spawn. Piped Wasm spawn waits for
instantiation. Drain stdout and stderr concurrently with stdin and wait.

A successful `spawn` returns the owning `Process` and an independent
`CellInstanceId`. The ID names one execution through cleanup. Copying the ID
neither keeps the Cell alive nor grants access to it. Delegating the Executor
or transferring the Process leaves the administrative owner unchanged.

The Host samples 32 bytes from OS entropy for every execution, including
siblings, replacement generations and launches after a Host restart. Uniqueness
is probabilistic. If entropy is unavailable, the spawn fails. A failed or
cancelled handoff publishes no ID. A stale ID must never resolve to a
replacement Cell, even if the image, owner and deployment are identical.

`CellInstanceId.bytes` contains exactly 32 bytes. The canonical text form is
`ww:cell:v1:` followed by 64 lowercase hexadecimal digits. Reject malformed IDs.

For both derivation methods, `ResourceLimits.wasm` carries `lifetime` and
`perInterval` fuel limits per Cell. Omission and `inherit` preserve a ceiling.
`restrictTo(n)` takes the smaller of the ceiling and `n`. A zero lifetime
permits preparation but runs no guest code. A zero interval limit is invalid.
A Runtime without a prepared profile rejects even an empty `native` field.
A container-only grant rejects `wasm`. A Runtime with both execution
backends accepts both fields. Each backend validates
its units before intersecting limits. Native CPU quota can decrease at
the fixed period. Memory bytes, PID count, open files and wall milliseconds
can decrease independently. `containers.any` preserves an authorized profile.
The current `containers.only` scope selects exactly one prepared profile. Only the Host [schedules fuel](../designs/fuel-scheduling.md#desired-quantum).

`singleUse = true` restricts the derived grant to one dispatch across all
aliases and descendants. False inherits the existing restriction, including
spent authority. The Host consumes permission immediately before irreversible
dispatch. Failure after that point does not restore permission. Callers can
pipeline a spawn on a derivation. Never retry a failed derivation on the parent.

### Listener targets

Both listeners resolve the target and verify its Host-issued Wasm provenance
before accepting streams or installing routes. A guarded handback can preserve
the original target and its method restrictions. An opaque proxy, foreign
Executor or unresolved generation cannot supply this proof. A compatible
caller alone does not establish target compatibility.

A stream listener needs only spawn authority on the Executor. The HTTP listener
also calls `executableCid` during registration. Use a completed `Runtime.load`
when the application requires preparation before registration.

The HTTP listener removes all guest-supplied `X-Wetware-Cell` response headers
regardless of case. It adds one `X-Wetware-Cell` header with the Executor
executable CID in text form. It preserves repeated headers such as `Set-Cookie`
in guest order.

The listener reserves one work slot and bounded shared body capacity before
spawning a WAGI Cell. Each request body has a 16 MiB limit. A declared
`Content-Length` above that limit returns 413 before spawn.

The 30-second request deadline starts at admission. The deadline covers route
dispatch, spawn, request-body reads, Cell execution, and response collection.
The Host streams body chunks to stdin while it drains stdout. Both P3 pipes
apply bounded backpressure.

Without `Content-Length`, the guest receives no `CONTENT_LENGTH` CGI variable.
The guest can consume a body prefix before a later size violation or client
disconnect. The Host then requests termination and retains the work slot until
`Process.wait()` confirms cleanup. If `Process.wait()` reports an error, the
Host retires that slot. A pending cleanup continues to hold the slot.

### Process

| Method | Signature | Description |
|--------|-----------|-------------|
| `stdin` | `() -> (stream: ByteStream)` | Writable stream to guest's stdin. |
| `stdout` | `() -> (stream: ByteStream)` | Readable stream from guest's stdout. |
| `stderr` | `() -> (stream: ByteStream)` | Readable stream of guest stderr when the caller requested `pipeStderr`. Otherwise reads return EOF. |
| `wait` | `() -> (exitCode: Int32)` | Repeatable observation of completed backend cleanup and exit status. Lifecycle-owner loss before proven cleanup returns an error. |
| `bootstrap` | `() -> (cap: Capability)` | Get the capability exported by the guest via `system::serve()`. |
| `kill` | `() -> ()` | Request termination; the response does not acknowledge asynchronous cleanup. |

`Process` owns execution lifetime. Cloning or passing it to another vat shares
ownership. Releasing one reference does not request termination while another
Process owner remains; final ownership loss at the backend requests termination.
Requests, responses, pipelines, and membrane wrappers can retain owning
references. Holding only stdin, stdout, stderr, or bootstrap capabilities does
not retain execution ownership.

Concurrent `wait()` calls may coexist. Cancelling one does not consume the
terminal result, and late calls can observe it while the Process capability
remains usable. A dispatched pending wait does not independently own execution.
Explicit `kill()` and final release use the same idempotent termination request;
the backend lifecycle continues asynchronous teardown independently.

Detected RPC disconnection releases ownership exported over that connection.
Failure detection is not instantaneous. Application-created capability cycles
can extend lifetime; Wetware-created transport cycles have a managed RPC
disconnect path that releases their exports.

There is no detach or daemon API, stable process identity, persistence, or
reconnection guarantee. PID0 has its own deployment-owned lifetime root.
Intentional orphaning is deferred: it would need independent backend ownership
and application-managed retirement. Fuel limits computation, not wall-clock
retention; blocked async work may consume no guest fuel.

### ByteStream

| Method | Signature | Description |
|--------|-----------|-------------|
| `read` | `(maxBytes: UInt32) -> (data: Data)` | Read up to `maxBytes`. Empty data reports a zero-byte request, peer EOF, or local close. |
| `write` | `(data: Data) -> ()` | Write data with bounded transport backpressure. Success reports local acceptance, not remote delivery. |
| `close` | `() -> ()` | Cancel pending I/O and close the stream. Repeated calls succeed. |

Reads and writes can progress concurrently. Calls in the same direction remain
serialized. Local close resolves pending and future permitted reads with empty
data. Local close fails pending and future permitted writes, including empty
writes, with `stream is closed`.

A write cancelled by local close may have delivered a prefix. Process stdin
uses a separate `ByteStream`; its accepted buffer remains readable before EOF
after write-then-close.

Closing a stream returned by `StreamDialer.dial` cancels both network pumps.
This close is abortive for buffered bytes that the network has not accepted.

### StreamListener (byte-stream mode)

| Method | Signature | Description |
|--------|-----------|-------------|
| `listen` | `(executor: Executor, protocol: Text, membrane: Membrane) -> ()` | Accept streams, spawn a handler, wire stdin/stdout, and forward the registration-time Membrane. |

Peer input EOF closes the accepted child's stdin without closing its output
direction, so delayed output can still reach the peer. One supervisor retains
Process ownership and both transport directions. A single non-renewable
30-second completion grace starts at the earlier observed input EOF or child
completion with pending output. It covers remaining handler work, output drain,
flush, and close without restarting between phases.

On timeout, cancellation, or transport/executor failure, the supervisor stops
gateway work, makes a bounded best-effort kill request, and releases its Process
and outstanding ownership-bearing RPC objects. The connection permit returns
when gateway-owned connection state ends; it does not certify remote child
cleanup. Backend teardown proceeds independently. A timeout does not
disconnect a shared Executor to stop one child.

The authoritative registration epoch check runs immediately before
`Executor.spawn()` dispatch after scheduling, without an intervening yield.
Stale admission returns the permit without spawning. Later epoch transitions
do not retroactively invalidate a dispatched spawn.

### StreamDialer (byte-stream mode)

| Method | Signature | Description |
|--------|-----------|-------------|
| `dial` | `(peer: Data, protocol: Text) -> (stream: ByteStream)` | Open stream to peer on `/ww/0.1.0/stream/{protocol}`. Returns bidirectional ByteStream. |

The Cell that invokes `dial` owns the negotiation and both stream pumps.
Delegating the dialer lets another Cell open its own streams. Forwarding an
established `ByteStream` keeps the original owner. Successful owner cleanup
requires both pumps to terminate.

### VatListener (capability mode)

| Method | Signature | Description |
|--------|-----------|-------------|
| `serveRaw` | `(cap: Capability, protocol: Text) -> ()` | Accept unauthenticated connections on `/ww/0.1.0/vat/{protocol}` and bootstrap each connection with the provided capability. |
| `serveAuthenticated` | `(cap: Capability, protocol: Text, policy: AuthorityPolicy) -> ()` | Create a fresh `Terminal` for each connection and expose the capability only after login satisfies `policy`. |

An epoch advance retires the registration. An established authenticated
connection can stay open, but calls through its old session fail with
`staleEpoch`. The peer must log in on a new connection to obtain a session
for the current epoch.

Vat listeners issued by the same Host share the configured connection budget
across grafts and epochs. An authenticated connection occupies one slot from
admission through RPC teardown, including while its session is stale.

### VatClient (capability mode)

| Method | Signature | Description |
|--------|-----------|-------------|
| `dial` | `(peer: Data, protocol: Text) -> (cap: Capability)` | Open connection to peer on `/ww/0.1.0/vat/{protocol}`. Bootstrap RPC and return the remote capability. |

## Service Cell Registration

The host does not inspect WASM custom sections to decide whether a binary is a
raw, HTTP, or vat service cell. Byte adapters receive their routing inputs
explicitly at registration time. Vat publication serves an already-existing
capability; spawn, bootstrap, wrapping, and attenuation happen before
`VatListener.serveRaw()` or `VatListener.serveAuthenticated()`.

## Implementation Constraints

### Component Model async execution

Wasmtime drives the generated P3 task. `std/system` composes one real
`capnp_rpc::RpcSystem` with one application Future. The guest contains no
Tokio, custom executor, poll loop, fixed liveness timer, task queue, generic
spawn, or channel runtime.

The `wit-bindgen` `async-spawn` and `inter-task-wakeup` features remain
disabled. Current first-party wake sources are P3 operations. A pure-Rust wake
source that becomes ready without a P3 operation is unsupported.

### Resource cleanup

Root-Future or Store cancellation drops Cap'n Proto and P3 resources in normal
Rust ownership order. The guest does not leak resources with
`std::mem::forget` and does not use a P2 resource-order workaround.

Store cancellation is not filesystem completion. Native filesystem work
admitted before cancellation retains its Host and Cell accounting until the
native work and result disposal finish. `Process.wait()` reports only after the
process filesystem completion proof resolves.

### Epoch guards

Host capabilities grafted by pid0 are wrapped in epoch guards. When the host
advances its epoch (e.g., on-chain state change), delegated copies also become
invalid and calls return `staleEpoch` errors. Re-grafting an ordinary child's
Membrane cannot add authority. The Host terminates the old PID0 and starts a
fresh PID0 for the new generation.

### Host I/O buffering

| Path | Buffering | Location |
|---|---|---|
| stdout and stderr | No adapter payload buffer; P3 handles share and flush the configured `AsyncWrite` | `crates/cell/src/proc.rs` |
| RPC transport | Independent 64 KiB buffer in each direction | `crates/cell/src/p3.rs` (`STREAM_BUFFER_CAPACITY`) |

P3 stdout and stderr completion waits for the underlying host flush. A finite
command can therefore complete without losing its final output bytes.

Runtime-free finite WAGI commands implement `wagi_guest::AsyncGuest` and export
with `wagi_guest::export_async!`. Finite WAGI commands that use `system::run`
retain `system::Guest`. Both forms must await `respond_bytes_async`. Its success
covers P3 stream acceptance and the configured host writer flush. It does not
cover HTTP client or network consumption. The helper constructs one contiguous
CGI response. A failure can occur after the writer accepts a prefix.

### Forward-progress limits

RPC can progress while the application awaits a supported P3 clock, transport,
stdin, or filesystem operation. Non-yielding CPU work and synchronous imports
can block other Futures inside the same Cell. The Host enforces fuel limits
across all guest tasks. The Process lifecycle owner certifies exit after native
cleanup.

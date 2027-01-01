# Architecture

This is the current architecture reference for Wetware's authority model.
For Cap'n Proto stream plumbing, P3 suspension, and deadlock analysis, see
[rpc-transport.md](rpc-transport.md). For the capability surface and
attenuation rules, see [capabilities.md](capabilities.md).

## Authority model

Wetware runs WASM cells with no ambient node authority. A **grant** is an
explicit delegation of a Cap'n Proto capability reference. Fixed platform
authority occupies typed `Membrane.graft()` fields. An application-defined
capability can use a parent-chosen name in `extras`; that name is neither an
authorization key nor a service lookup mechanism.

PID0 and ordinary children receive the same bootstrap interface:

- **PID0** is trusted by construction. It receives a broad process-local root
  `Membrane`. Its first graft records the current generation in host state.
- An **ordinary child** receives the narrow `Membrane` reference supplied to
  `Executor.spawn()`. Null fields represent withheld capabilities.

The PID0 `Membrane` is process-local. PID0 does not publish a base compatibility
payload on bare `/ww/0.1.0`. Authenticated vat services and byte streams remain
available under `/ww/0.1.0/vat/*` and `/ww/0.1.0/stream/*` respectively.
`Process.bootstrap()` is distinct: it is the parent-held capability exported
by a guest that uses `system::serve()`.

```
HOST PROCESS
│
├─ pid0 boot
│  process-local root Membrane → trusted pid0
│       ├─ Membrane.graft() → epoch-scoped typed authority
│       └─ initialize returns ok → Host commits bound generation
│
└─ ordinary child spawn
   Executor.spawn(parent-selected Membrane)
       → same Membrane reference → ordinary child bootstrap
       → fixed substrate + exact delegated authority
       → (only if granted) Executor → grandchild with another Membrane
```

The PID0 graft contains `peerId`, `Stat`, grouped network capability
references, grouped routing references, runtime, authority, optional identity,
application-defined extras and the generation's `commandPath` metadata.
Local PID0 grafting has no `AuthPolicy`.
Authenticated vat publication remains separate: each inbound stream receives
a fresh `Terminal` that verifies login before returning policy-selected service
authority.

## Boot and child creation

`ww boot` freezes the installed FHS baseline and local mount sources once.
Deployment composes baseline, authoritative Stem head, namespace images, and CLI
operations in that order. Deployment then selects `/boot/kernel.wasm` against
the explicit effective root CID. The prepared result carries the verified file,
exact component bytes, byte-derived runtime identity, and static validation.
The same prepared root and kernel enter generation construction.
The Host checks the [execution generation](capabilities.md#execution-generation)
of the effective kernel and selected services before launching PID0.

Kernel selection verifies UnixFS blocks and rejects symlinks, unsupported types,
invalid traversal, and logical components larger than 8 MiB. Static validation
uses the canonical Wasmtime engine and shared native P3 validator. The validator
requires transport `open`, the asynchronous
`wetware:kernel-runtime/boot@2.0.0#initialize: async func() -> result<_, boot-error>` export,
and the native P3 command export.
Preparation does not execute guest code, grant root authority, or publish current
identity. Structural validation does not prove runtime graft or readiness.

An accepted epoch revokes previous authority before replacement preparation.
Old PID0 and filesystem ownership finish teardown before replacement activation.
Final launch admission rejects superseded candidates. Current kernel identity
belongs to the admitted generation and disappears while the epoch is unrooted.
The Host's persistent libp2p PeerId remains independent of kernel replacement.
Identical kernel bytes can reuse compilation results without reusing authority
or readiness. Logical cancellation releases a compilation waiter; a native
compiler retains its physical admission until completion.

Installation consumes authenticated release payloads. A valid image can inherit a
missing kernel from the baseline through composition. Invalid selected content
never triggers fallback.

After generation admission, the Host starts one 30-second monotonic deadline
before the initial fuel decision. The existing five-second instantiation limit
also applies. The Host calls `initialize` exactly once in the new Store.
The packaged kernel initializes logging and registers only the selected services.
An `ok` result permits the Host to enter `wasi:cli/run@0.3.0#run` in the same
Store. The deadline stays active until the first successful readiness commit.
Termination and timeout use the generation's existing worker and cleanup owners.

Inside `initialize`, the Rust PID0 follows this sequence:

1. Call `Membrane.graft()` once.
2. If the graft supplies an HTTP listener, load `$WW_ROOT/bin/status.wasm`
   and register `/status` with a `Membrane` containing only `peerId` and `Stat`.
3. If the Host supplies `auth.register`, load `$WW_ROOT/boot/auth.wasm` and
   spawn the policy Cell with a [separate grant](capabilities.md#stock-policy-cell).
   Register its bootstrap export and wait for the Host's readiness handshake.
4. If `$WW_ROOT/boot/discovery.wasm` exists and the effective `WW_DISCOVER`
   value is not `off`, read the root `discovery.interfaces` and
   `discovery.connectivity` extras, load the component, and spawn one
   discovery Cell with a narrow `Membrane` containing only `peerId` metadata
   and those directly forwarded extras. The Host resolves explicit `--discover`
   before `WW_DISCOVER`, then the default `228.8.8.8:8822`, and supplies the
   canonical effective value or `off` to PID0 as `WW_DISCOVER`. PID0 forwards
   the effective endpoint to the child environment. Absence of the component or
   opt-out disables discovery launch before root authority is required. The
   stock FHS includes the component; an effective whiteout that removes it or
   an explicit opt-out disables activation, while an effective replacement uses
   the replacement bytes.
5. Return `ok` only after all selected services initialize.

During `run`, PID0 retains the policy and discovery `Process` objects and waits
for either exit. Any policy or discovery exit or loss of a wait fails PID0. A
PID0 without selected services awaits forever. Deployment retires the
generation.

PID0 does not poll for stale epochs and does not re-graft. The Host owns epoch
awareness, PID0 termination, and PID0 replacement.

### R2 boot qualification

Build the candidate FHS with `make fhs`. Inspect the staged kernel with
`wasm-tools component wit target/fhs/boot/kernel.wasm`. With a disposable
Kubo 0.43.2 at `WW_TEST_KUBO_ADDR`, run
`cargo test --locked --test pid0_e2e -- --test-threads=1`. The suite covers
installed boot, failed startup, epoch replacement and recovery. Run
`python3 tests/test_cli_run.py` for packaged owner-policy admission and command execution. The Rust kernel configures these services directly. It does
not evaluate `init.glia`. The Host does not probe readiness with a second
`Membrane.graft()` (#524).

For managed native replacement, select two distinct reviewed Host revisions
that support this boot ABI. Verify the retained installed FHS starts on both.
Record the Host revisions, kernel digest, cold and repeated time to
`/readyz`, a successful `/status` request, authenticated command behavior,
and forward and rollback results. A pre-contract installed kernel fails static
validation on the R2 Host.

The spawn lattice is deliberately small:

```
Runtime ──load(Executable)──> Executor ──spawn(args, env, membrane, pipeStderr)──> Process
```

`Runtime` authorizes loading Wasm within an explicit scope. Locator inputs
require acquisition rights. The [login issuer](capabilities.md#execution-issuance-contract)
can also bind an `Executor` directly. An `Executor` fixes one executable.
Spawn, inspection and derivation require separate method grants.
`Process` owns the lifetime of one child
(stdio, lifecycle, and optionally its guest export through
`Process.bootstrap()`). A child receives `Runtime`, an `Executor`, or neither
only through an explicit grant.

Process clones and remote references share execution ownership. Final backend
ownership loss requests termination; holding only stdio or bootstrap references
does not keep the child alive. `wait()` is repeatable cleanup observation and
`kill()` only requests termination. Managed RPC disconnect releases exported
ownership and cuts runtime-created transport cycles. See
[RPC transport](rpc-transport.md#process-ownership-and-cleanup) for the lifetime
contract and gateway admission accounting. Intentional daemon ownership is
deferred; PID0 retains its separate host ownership root.

Host diagnostics can read a bounded, owner-local filesystem snapshot through
the existing `FsCompletion` handle. [Filesystem snapshots](filesystem-snapshots.md)
defines receipt counts, cleanup phases, freshness, and unavailable outcomes.

Each `Membrane` server owns only its delegated references. Repeated `graft()`
calls return the same authority surface and cannot recover omitted authority.
Every successful graft includes a non-empty `peerId`; missing or empty metadata
is an error. Fixed platform authority is statically named in the schema. Only
`extras` retains dynamically named application capabilities.

## Capability routing, provider routing, and interposition

Delegated capabilities are opaque Cap'n Proto references. A child `Membrane`
returns its selected references as-is.

- A host-implemented granted capability routes directly to the host.
- A sibling-implemented capability routes through the host hub to that
  sibling.
- A parent-implemented or intentionally wrapped capability routes through the
  parent.

The local `receiverHosted` path collapse is preserved. An attenuation wrapper
is an intentional interposition point; it restricts a granted reference rather
than converting the child bootstrap into a forwarding membrane. Cross-node
three-phase handoff remains an upstream limitation.

Provider routing uses two narrow Cap'n Proto capabilities. `routing::Finder`
observes provider records through bounded WAN and LAN queries.
`routing::Announcer` asserts that the Wetware host PeerID provides a CID. A
parent can delegate one reference without delegating the other.

Finder deduplicates PeerIDs across both DHTs, limits delivery to the caller's
`count`, and uses a single-slot transfer to the streaming sink. The swarm
retains at most `min(count, 16)` selected results while that slot is occupied.
Sink failure, epoch expiry, and a 30-second deadline cancel the remaining
provider and peer-routing queries through a per-request cancellation token. The
deadline includes swarm-command admission.

Finder returns a snapshot of eligible routes from the Host's bounded peer
store. Identify snapshots, exact LAN and WAN peer-routing results, and
authenticated ordinary outbound connections supply independent evidence.
A lookup does not extend an evidence deadline. Failed routes enter
temporary backoff.

When an application stream needs a new connection, the Host selects routes
again for the requested PeerID. An explicit address list excludes additional
Identify and Kademlia candidates for that dial. An empty list fails the dial.
Ordinary stream dials and discovery dials use stock libp2p SmartDial enabled
on the Swarm: SmartDial ranks QUIC first with native staggered TCP fallback
instead of a Wetware fallback scheduler. The Host no longer sets a per-dial
concurrency override (or a global dial concurrency factor, which SmartDial
ignores). Existing connections, Kademlia, relay and DCUtR keep their own dial
options and conditions within the same Swarm pending-connection limit.
Peer authentication grants no application capability.

Discovery admission is interface-scoped for candidate provenance and
generation retirement, not for outbound socket binding. `Net::dial_discovered`
hands one bounded, deduplicated candidate address list for one peer to a
single stock `DialOpts`; OS routing selects the outbound interface for TCP
and QUIC, and expected PeerID verification rejects a route to another
identity on the first transport that completes (a wrong-peer completion fails
the dial and can preempt other candidates; a wrong identity is never
admitted). Ordinary OS routing is accepted for both transports: discovery on
one interface does not guarantee unicast connection establishment through
that interface, and strict outbound interface confinement is withdrawn as an
R3 requirement (it may be revisited upon demonstrated need, preferably
upstream). The custom interface-scoped TCP transport and its qualification
were removed.

The Host tracks pending discovery attempts by `ConnectionId` until success or
failure, with a provisional four-submission budget inside the Host's 16
pending outbound connections. Each submission may carry up to eight candidate
addresses and stock SmartDial constructs one dial future per address, so the
budget bounds pending `ConnectionId`s/submissions, not transport sockets
(worst case 32 TCP dial futures across four full submissions). Discovery
results do not mix with ordinary route
feedback; Identify and Kademlia still process their own evidence
independently. A pending discovery dial permits one independent ordinary dial
for the same peer, and discovery failure cannot complete that dial or drain
its queued streams. Retiring a generation blocks new and stale submissions
and denies a late authenticated result, but stock Swarm cannot abort an
already-dispatched handshake; its pending ID and socket remain until the
transport terminates. Established connections survive retirement. When the
effective root contains `/boot/discovery.wasm` and discovery is not opted out,
the Host initiates LAN discovery through the production `HostDiscovery`
runtime; absence or opt-out starts no observer or multicast membership.

The [discovery transport](discovery-transport.md) qualification covers
loopback SmartDial selection and fallback, overlapping Linux interfaces, the
multi-Host container scenarios and cancellation limitations. Multi-interface
qualification on macOS remains open.

Each Announcer has an owner lease. Duplicate provision by one lease is
idempotent. Multiple leases can own the same CID. The final owner release
removes the local WAN and LAN provider records, which stops future
republication. Remote records already propagated through Kademlia expire
naturally.

Canonical routing-key derivation is not an RPC capability. Components can
optionally import `wetware:routing/key@0.1.0`, which computes
CIDv1/raw/BLAKE3-256 text without a graft, membrane, or epoch guard. Components
that omit the import do not receive its bindings.

## Epoch and PID0 lifecycle

An **epoch** is a host-local authority generation. Every host process starts
its deployment baseline at epoch `0`. Each accepted authoritative transition
uses checked local increment, including updates before the first rooted boot
activation. Backend revisions, Atom blocks, timestamps, and
provenance do not become `Epoch.seq` and do not survive a process restart.

An optional `stem::Source` establishes the authoritative mutable base head.
The backend adapter applies its consistency rule before returning an update.
The Atom adapter checks the expected chain ID and reads `Atom.head()` at the
trusted Ethereum node's finalized block hash. Contract events are advisory.
The IPNS adapter fetches raw signed records through Kubo HTTP Routing V1, validates them locally, and
maps an exact `/ipfs/<cid>` binding with no subpath to `Head`. Another validly
signed value maps to `InvalidHead`. Atom revision and IPNS sequence remain
private Source state. Neither value becomes `Epoch.seq`.
Without a Stem, deployment composes the configured frozen layers at epoch `0`
and starts no source task.

`deployment` owns every transition. After it accepts a Source update, it first
publishes the incremented epoch with `root: None`. That publication closes
readiness, invalidates host-issued references, and expires route leases.
Deployment then terminates the current PID0 while it pins, merges, and pre-warms
the candidate root. The physical `CidTree` root remains unchanged during this
work.

PID0 exit and cancellation of supervision also retire the current generation.
Deployment reserves the next sequence before launch. The worker and supervisor
can each publish that sequence with `root: None` only while the retiring
sequence is current. Pending logins cannot commit after retirement. Direct and
delegated epoch-scoped references expire before cleanup finishes. If an update
races with exit, the first update uses the same reserved sequence. Retirement
alone does not start another PID0.

After preparation and old-generation teardown both complete, deployment drains
queued Source updates. A newer update discards the prepared candidate and
starts preparation for the newer local epoch. Otherwise deployment swaps
`CidTree` and synchronously publishes the same epoch with `root: Some(...)`.
No await occurs between those operations. Deployment starts the next
`kernel::Generation` only after rooted publication, so two kernel generations
cannot be live at the same time.

An `InvalidHead` is an authoritative transition. Deployment publishes
`root: None`, terminates old PID0, remains alive without a replacement, and
waits for a later valid update. A Source error does not advance the epoch and
does not revoke the current deployment.

The IPNS Source treats transport failure and signed expiry differently. A
fetch failure preserves current authority before the accepted record's EOL.
`Source::next()` races retrieval and retry against that EOL. If no valid
replacement arrives first, the Source emits one `InvalidHead`. Deployment then
applies the same revoke-first transition used for every authoritative invalid
head. A later valid record can establish a new rooted generation.

The Source persists each accepted raw signed record before it returns an
update. The persisted record is an ordering floor across restarts. An expired
persisted record still rejects older records, but its value does not seed the
boot deployment. Exact duplicates, higher-order records with the same value,
and valid same-value EOL refreshes do not advance the deployment epoch.
Same-sequence records with different values are treated as publisher
equivocation and do not replace the accepted binding.

Deployment retries classified transient preparation failures with jittered
exponential backoff. Readiness stays closed and the old PID0 stays terminated
during retry. A newer authoritative update supersedes in-progress preparation
or retry. PID0 owns guest composition and service-setup failures; deployment
does not reinterpret a kernel result as a preparation failure.

The Host captures each generation's epoch sequence and filesystem root before
spawn. PID0's process-local graft uses that captured sequence. The graft fails
if the live epoch has changed. The Host readiness commit also rejects a
captured sequence that is no longer live. PID0 therefore cannot combine one
generation's filesystem root with another generation's authority or readiness.
Rapid advances converge to the newest rooted epoch. A superseded
`PreparedRoot` does not activate.

Route registrations are epoch-scoped and identity-owned. A stale registration
stops dispatching immediately, and cleanup from an old registration cannot
delete a fresh replacement. Route liveness does not change
`KernelReadyGate`.

When PID0 returns `ok` from `initialize`, the Host commits the generation
bound by the process-local graft under the authoritative epoch borrow.
Externally observed `/readyz` requires both kernel readiness and, when the HTTP
route registry is configured, at least one live route. Without a route
registry, the route condition is satisfied.

## Host-owned IPNS publication

The default `ww` namespace uses `~/.ww/identity` as both the host identity and
the IPNS signing identity. The host Peer ID and canonical Base36 IPNS name
derive from the same public key. Rotating the identity changes both names.

Wetware signs and verifies IPNS records through the pinned `rust-ipns`
implementation. Kubo transports the raw protobuf through
`GET` and `PUT /routing/v1/ipns/{name}`. Kubo does not receive the private key
and is not the cryptographic authority. The temporary `rust-ipns` git pin is
commit `c6770c290e4aa03f5cf6e550f44ac518308b7094`, pending upstream PR #503 or a
release that contains the reviewed V2-only validation fix.

Publisher and follower state lives below private `~/.ww/ipns/`, outside the
publishable `~/.ww/fhs/` tree. The canonical state object is the raw signed
record. Wetware assumes one running process per private state directory and
trusts local state against rollback. The storage layer does not coordinate
multiple writers or defend against malicious filesystem rollback.

The host publisher reconciles its persisted record with valid network state,
persists a new signed record before `PUT`, and retries failed publication with
the same bytes. Changed values increment sequence. Same-value refresh keeps
sequence and extends EOL. A newer network record with a different value
advances the durable floor but stops publication with a single-writer conflict;
Wetware does not overwrite that record automatically. The host republisher uses
a 48-hour lifetime, five-minute TTL, four-hour refresh interval, one-minute
initial delay, and five-minute retry delay. A followed third-party IPNS Stem
never creates a publisher.

Guest provider routing does not expose IPNS resolution, publication, or host
signing authority. Removing the legacy guest `Routing.publish` method does not
change this host-owned HTTP Routing V1 lifecycle.

## Fixed execution substrate

Every child has local computation, args and environment selected at spawn,
stdio, clocks, randomness, and process lifecycle. These are substrate
facilities, not application grants.

An image-backed Cell reads its read-only image root through its `CidTree`. A
byte-loaded `Executor` gets a private empty read-only root. Every child has a
private writable `/tmp`, cleaned up with its lifecycle.

An explicit `/ipfs/<cid>/...` path resolves through the image `CidTree` when
the CID is the active root. Other known CIDs require optional host cache and
pinset wiring. Without applicable wiring, the path fails instead of falling
back to a global host service. The guest VFS has no namespace resolver for
`/ipns/...` or `/ipld/...`.

Host-internal Kubo operations can resolve image layers, populate caches, manage
pins, and publish content. Guest provider routing is separate: `Finder` and
`Announcer` exchange provider records, not content bytes. Neither facility adds
a guest RPC content-read surface. A read may nevertheless use node network,
disk, cache, and eviction resources. Known CIDs are copyable bearer locators,
not confidential object references.

## Security claim and boundary

The supported claim is precise:

> Spawned local children receive only explicit parent grants and cannot
> reacquire the enumerated node-authority capabilities through bootstrap,
> lexical capture, Runtime propagation, arbitrary-name resolution, or known
> fallback paths.

This is not a claim of total confinement, node-wide least authority, complete
information-flow security, absence of covert channels, or complete resource
isolation. Documentation and deployments must distinguish intentionally granted
capabilities, accepted substrate channels, CID-bearing information and resource
effects, remote authenticated authority issuance, and explicitly insecure modes
such as `--insecure-ephemeral`.

## Image layout

The image root visible to pid0 follows the FHS convention:

```
<image>/
  boot/kernel.wasm  # PID0 selected by the Host from this effective root
  bin/<name>.wasm   # application component produced by ww build
  bin/status.wasm   # status component loaded by the shipped Rust PID0
  boot/auth.wasm    # active user Terminal authorization policy
  boot/discovery.wasm # supervised discovery Cell (default-on, opt-out)
```

PID0 uses explicit FHS paths for the status component, `/boot/auth.wasm` and
`/boot/discovery.wasm`.
All ordinary command admission uses the authenticated user Terminal and active
policy. The proposed stock application path uses the
[provisioned application launch contract](application-launch.md).
Image layers may be merged per file. Their composition and Stem integration
are described in [images.md](images.md); neither changes the ordinary-child
grant rule described above.

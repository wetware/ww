# AI Context

Concise reference for AI agents working with Wetware.  Skills
read this on demand -- it is NOT embedded in the system prompt.

For full details, read `doc/architecture.md` and the files
referenced below.

---

**Wetware** is a peer-to-peer operating system for autonomous agents.
Agents run as WASM processes called **Cells** with no ambient node-control
authority. Node-control operations require explicitly granted capabilities.
Cells also receive fixed WASI stdio, arguments/environment, clocks, randomness,
an image-root filesystem, and private writable `/tmp`. Known-CID reads depend on
the execution context's root or cache wiring. See
[WASI host functions](api/wasm-guest.md#wasi-host-functions).

**Cells** are the unit of computation. Each Cell is a native
`wasm32-wasip3` component. Async RPC Cells receive one capability-granted
`wetware:transport@0.2.0` connection. Byte and HTTP handlers also use stdio.
The Host sets no `WW_CELL_MODE` value. A caller can supply one in the guest environment.

| Listener | Guest inputs and outputs |
|----------|--------------------------|
| HTTP | CGI request metadata in the environment (including `REQUEST_METHOD`), request body on stdin, CGI response on stdout |
| Raw stream | Incoming stream bytes on stdin, outgoing stream bytes on stdout |
| Vat | RPC calls on an existing capability supplied at registration. A connection does not spawn a guest. |

The packaged PID0 implementation is `std/kernel`. For each epoch, the Host selects
`/boot/kernel.wasm` from the final effective FHS. Installation consumes an
authenticated software package; runtime never falls back to embedded bytes. PID0 uses the granted P3 transport for Cap'n Proto RPC. PID0 receives
the broad process-local root `Membrane`. Each ordinary child receives the
parent-selected `Membrane` supplied to its spawn or listener registration.

Architecture (three layers):
- **Host** (`ww` binary): boots a libp2p swarm, prepares each effective
  `CidTree` root, and owns PID0 replacement across epochs.
- **Kernel** (`std/kernel`): calls `membrane.graft()` once, loads
  `$WW_ROOT/bin/status.wasm`, passes a narrow status `Membrane`, installs `/status`, returns
  `ok` from `initialize`, and normally remains alive until Host termination.
  When the operator provisions a command recipient and image, PID0 also registers
  the authenticated `command` vat before readiness. When
  `/boot/discovery.wasm` exists under `WW_ROOT` and the effective
  `WW_DISCOVER` is not `off`, PID0 also composes one discovery Cell with only
  `peerId` metadata and directly forwarded `discovery.interfaces` and
  `discovery.connectivity` extras; absence or opt-out disables launch. The
  Host resolves explicit `--discover` before `WW_DISCOVER` and the default
  `228.8.8.8:8822`, includes the component in the stock FHS, and honors
  effective whiteout removal.
- **Ordinary children**: spawned with the `Membrane` reference selected by the
  parent. The host forwards that object as the child bootstrap.

Key abstractions:
- **Membrane**: the common Cell bootstrap interface. Root and child servers
  return different typed authority surfaces from the same `graft()` method.
- **Epoch lifecycle**: an advance stales host-issued guarded references. The
  Host terminates the old PID0, prepares the effective root, and starts a fresh
  PID0 for the new generation.
  Repeated child grafts cannot recover omitted authority.
- **FHS images**: one installed, explicit CID, or Stem-selected materialized
  UnixFS root, followed by explicit namespace and positional overlays.
  Directories merge recursively. Invalid selected kernels fail preparation.
- **Cap'n Proto RPC**: bidirectional -- both host and guest can serve
  and consume capabilities.
- **Network transport**: authenticated vat services use
  `/ww/0.1.0/vat/*`; byte streams use `/ww/0.1.0/stream/*`.

The Host↔PID0 ABI is version 3. No ABI-v2 compatibility shim exists.
Wetware does not embed an LLM. "Agent" means any autonomous process: AI,
human, or script. Wetware controls the authority available to that process.

Typed fields after PID0 grafting. Ordinary children receive only fields held by
their parent-selected Membrane:

| Capability | Purpose |
|------------|---------|
| peerId | Stable copied node identity metadata |
| Stat | Current listen addresses and connected-peer count |
| Network | Grouped nullable stream, vat, and HTTP authority |
| Runtime | Pull and verify content, load authorized executables and derive narrower Runtime grants |
| Finder (`routing.finder`) | Bounded, deduplicated Kademlia provider discovery |
| Announcer (`routing.announcer`) | Announce the Wetware host PeerID for an owner epoch |
| Identity | Host-side signing (private key never enters WASM) |
| HttpClient | Outbound HTTP requests |
| StreamListener / StreamDialer | P2P byte streams for raw cells |
| VatListener / VatClient | Cap'n Proto RPC for capnp cells |

Canonical CIDv1/raw/BLAKE3 routing-key derivation is the optional pure
`wetware:routing/key@0.1.0` WIT import. It is not a capability reference.

Grant authoring must prefer an image-bound Executor over Runtime, scoped Signer
over Identity, Finder without Announcer when observation is sufficient, and a
capability protocol over bearer tokens in args/env.

Rebuild execution-aware components for the [same execution generation](capabilities.md#execution-generation).
Keep source access separate from permission to execute. Stock registration permits
Wasm execution. A Host built with `native-pull` can also offer OCI acquisition.
The OCI root CID identifies the [portable image](designs/runtime-pull.md#portable-image-identity).
The Host selects a platform. Prepared grants and Executors bind the selected manifest.
[Prepared Native Cells](native-cells.md) require explicit
operator and policy authorization. [Listener targets](api/wasm-guest.md#listener-targets)
must resolve to trusted Host-issued Executors. Preserve per-capability
method guards through delegation and handback.

Software lifecycle boundaries:
- `install`: Host, baseline FHS, and identity; no daemon or namespace publication.
- `image upgrade`: authenticated baseline only; no native replacement or restart.
- `upgrade`: `UpgradeCoordinator` authenticates, stages, stops, replaces, restarts,
  checks loopback readiness, and commits or recovers. Automatic replacement is
  limited to managed GNU ARM64 Linux/systemd and ARM64 macOS LaunchAgents. Ordinary startup ignores native journals.
- `uninstall`: owned software and service removal; preserve private user state.
- `daemon install/uninstall`: disabled registration or checked removal with backup.

`perform` has no aliases. `init`, `build`, and `push` remain project scaffolding,
artifact compilation, and content publication. `/bin` is an artifact namespace,
not an execution policy. `ns` edits startup overlays; it does not promote a head.
See [installation and recovery](installation.md) for current integration gates.

Quick start with Kubo running and an installed identity:
```
rustup toolchain install nightly-2026-08-30 --component rust-src
make
cargo run --locked -- boot --fhs-root "$PWD/target/fhs" --http-listen 127.0.0.1:2080
curl http://127.0.0.1:2080/status
```

Guest async model: Wasmtime P3 drives one generated task. `std/system` selects
one real `RpcSystem` with the application Future. Wetware has no guest
scheduler, polling timer, spawn API, or channel runtime.

Cap'n Proto concurrency model (E-ordering):
Cap'n Proto preserves message order, but async method calls can remain in
flight concurrently. Implementations define synchronization for shared state.
`ByteStream` serializes calls per direction and permits one read and one write
to progress concurrently. Pipelining lets you chain calls on promises.

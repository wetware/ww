# Runtime acquisition

## Current contract

The [Runtime API](../api/wasm-guest.md#runtime) separates acquisition,
loading and execution. Both backends use the same session Runtime.

| Operation | File content | OCI image |
| --- | --- | --- |
| `Runtime.pull(source)` | Retrieve and verify bytes. Return the file CID and raw BLAKE3 identity. | Resolve a registry reference or IPFS layout. Verify the Host-selected branch. Return the root CID, manifest CID, platform, pinned reference and byte counts. |
| `Runtime.load(executable)` | Accept supplied bytes or retrieve an authorized source. Verify identity, compile and return a bound Executor on success. | Select an approved prepared profile by manifest CID and platform. Return its bound Executor. |
| `Executor.spawn(...)` | Run the bound component. | Run the approved command with the bound profile and limits. |

The [CLI](../cli.md#ww-pull) uses local Kubo or OCI acquisition by default.
With `--host`, the authenticated session must supply a Runtime. A pull
returns metadata only. It never issues an Executor, prepares an archive
or validates a file as an executable Wasm component.

## Portable image identity

The root OCI index CID identifies a multi-platform image across Hosts,
just as a component CID identifies Wasm bytes. A direct single-platform
manifest serves as its own root. Both OCI CIDs use CIDv1/raw/SHA2-256
over the exact object bytes.

For example, the registry tag `rust:bookworm` can change between requests.
The target Host resolves the tag and pins the root. It selects one
`linux/arm64` manifest and verifies only that branch and its dependencies.
Keep both `ContainerAcquisition.root` and `image.manifest` for inspection
and audit. Two indexes can select the same manifest while identifying
different portable images.

For an IPFS source, the UnixFS directory CID locates the layout.
If `index.json` references an OCI index, the referenced index bytes
determine the root CID. If `index.json` directly lists manifests for
multiple platforms, its exact bytes determine the root CID.

## Execution identity

`LoadOutcome.loaded.executableCid` and `Executor.executableCid()` report the
same public CID. `Executor.withLimits` preserves that CID. For containers,
`LoadOutcome.loaded.resolvedContainer` records the selected branch separately.

| Binding | Public CID | Resolved manifest and platform |
| --- | --- | --- |
| Exact prepared `container` | Selected manifest CID | From the authorized Host profile. Older providers can omit this field. |
| Portable `containerRoot` (future) | Portable root CID | Required. The Host must verify the branch under that root and authorize its execution. |

Two roots can select the same manifest and share a prepared result. Each
Executor must retain its own public CID. Keep the verified mapping from
each root to the selected manifest and platform for audit. A cache entry,
receipt or load result cannot establish that mapping on its own.

## Authorization and lifetime

[Issuance](../capabilities.md#execution-issuance-contract) intersects Host
configuration, PID0 registration and policy requests. A Runtime can retain
source rights only within that ceiling. `Runtime.withLimits` cannot restore
rights that a parent dropped. A finite list of executable identities does
not authorize resolution of arbitrary locators. An exact raw Wasm CID
can identify both the source and the executable. A manifest CID alone
does not identify a registry, repository or IPFS layout.

The current Host rejects `Executable.containerRoot` during load and direct
issuance. An exact `containers.only` grant authorizes only the approved
prepared manifest and platform through `Executable.container`. It grants
no rights to an index or its siblings. Even a direct manifest with equal
root and manifest CIDs cannot switch binding modes.

The direct issuance route accepts an independently known identity. A direct
Wasm Executor can retrieve its exact raw CID at spawn when the issuer
authorized that retrieval. Direct inline Wasm and prepared container
Executors use supplied content. No direct Executor exposes `pull`.

Sealing ends issuance. Login commitment activates staged grants and binds
the administrative owner. The Host checks source rights even on cache hits
and attributes each pull to the Runtime owner. Epoch retirement blocks new
calls and stale results. A retained Process keeps its original owner.
Closing an old Terminal connection releases references on that connection.
Loss of the final owning reference requests termination.

## Storage and resource limits

File acquisition uses bounded Kubo reads without a durable pin. OCI
acquisition uses [native-oci](../../crates/native-oci/README.md) with its
per-image limits and single-writer layout lock. Blobs share storage by
digest. The writer verifies the selected graph before publishing an index
entry. Interrupted transfers can leave verified blobs for reuse. The next
writer removes the reserved partial object.

The Host accounts for foreground I/O. A blocking registry request can
outlive its caller. The worker retains its permits and checks the epoch
before publishing the index. The OCI layout remains separate from approved
prepared stores, execution receipts and quarantine state.

## Subsequent work

- **Native loading.** Extend `Runtime.load` to acquire missing content
  when authorized and prepare the selected image on demand. Resolve a
  mutable reference once. Verify the selected manifest against the root,
  then authorize and bind that branch through preparation and spawn.
  Require compatible Host, store and supervisor evidence before accepting
  portable bindings. Preserve the existing distribution and boot pins.
  A denial ends the request. Never treat a timeout,
  verification failure or denial as missing content.
- **Prepared cache.** Key prepared results by selected manifest CID,
  platform and preparation profile. Preserve each root and distribution
  pin as audit evidence. Check grant, command and adapter restrictions
  independently on reuse.
- **Cache management.** Bound Host cache bytes and concurrent acquisitions.
  Track LRU order, active readers and workload ownership. Protect prepared
  content until the last dependent workload releases it. Linux reads the
  archive at startup. The macOS guest can retain the shared path for the VM
  lifetime. Keep macOS boot asset changes separate.

Granular registry restrictions, per-user quotas and bandwidth limits remain
deferred.

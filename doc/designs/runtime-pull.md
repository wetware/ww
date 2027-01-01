# Runtime acquisition

## Current contract

The [Runtime API](../api/wasm-guest.md#runtime) separates acquisition,
loading and execution. Both backends use the same session Runtime.

| Operation | File content | OCI image |
| --- | --- | --- |
| `Runtime.pull(source)` | Retrieve and verify bytes. Return the file CID and raw BLAKE3 identity. | Resolve a registry reference or IPFS layout root. Verify the selected graph. Return the pinned reference, manifest CID, platform and byte counts. |
| `Runtime.load(executable)` | Accept supplied bytes or retrieve an authorized source. Verify identity, compile and return a bound Executor on success. | Select an approved prepared profile by manifest CID and platform. Return its bound Executor. |
| `Executor.spawn(...)` | Run the bound component. | Run the approved command with the bound profile and limits. |

`PullSource` separates a locator from the identity that binds an Executor.
For example, `rust:bookworm` can change between requests. A pull can resolve
the tag to an index and select one `linux/arm64` manifest. The index pin
records distribution provenance. Execution uses the selected manifest CID
and platform. No caller can replace the source on a bound Executor.

The [CLI](../cli.md#ww-pull) uses local Kubo or OCI acquisition by default.
With `--host`, the authenticated session must supply a Runtime. A pull
returns metadata only. It never issues an Executor, prepares an archive
or validates a file as an executable Wasm component.

## Authorization and lifetime

[Issuance](../capabilities.md#execution-issuance-contract) intersects Host
configuration, PID0 registration and policy requests. A Runtime can retain
source rights only within that ceiling. `Runtime.withLimits` cannot restore
rights that a parent dropped. A finite list of executable identities does
not authorize resolution of arbitrary locators. An exact raw Wasm CID
can identify both the source and the executable. A manifest CID alone
does not identify a registry, repository or IPFS layout.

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
  mutable reference once. Keep the same immutable identity through approval,
  preparation and spawn. A denial ends the request. Never treat a timeout,
  verification failure or denial as missing content.
- **Prepared identity.** Define how the selected manifest, platform,
  preparation profile, command and adapter pins identify a prepared result.
  Current stores also bind distribution provenance. Preserve that evidence
  when different sources select the same manifest.
- **Cache management.** Bound Host cache bytes and concurrent acquisitions.
  Track LRU order, active readers and workload ownership. Protect prepared
  content until the last dependent workload releases it. Linux reads the
  archive at startup. The macOS guest can retain the shared path for the VM
  lifetime. Keep macOS boot asset changes separate.

Granular registry restrictions, per-user quotas and bandwidth limits remain
deferred.

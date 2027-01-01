# ContainerStore acquisition, cache and execution boundaries

Status: owner-ratified architecture. The acquisition slice in #1470 implements
the capability, owner-bound issuance and explicit remote pull only. Host cache
management and Runtime execution integration remain independent review slices.

## Ratified model

1. **Host-bounded acquisition.** `ContainerStore` acquires any supported image
   within the Host's configured acquisition boundaries. Granular registry and
   repository allowlists are deferred. The supported image profile, trusted
   endpoint/default-registry configuration, Kubo configuration and existing
   per-acquisition bounds define the boundary.
2. **Shared Host cache.** The Host owns a shared, content-deduplicated OCI
   cache with configurable maximum size, bounded concurrent acquisitions, LRU
   eviction and protection of active workloads. Acquisition operations are
   attributed to users. Per-user quotas and bandwidth limits are deferred.
3. **Lazy preparation.** `ContainerStore` acquires and verifies OCI content.
   `Runtime` prepares authorized images on demand and caches prepared results
   under resource limits. Acquisition never prepares or executes an image.
4. **Transparent run acquisition.** `ww run` requires `ContainerStore` when
   content is missing. It must never retry acquisition after an authorization
   denial. Immutable image identity is preserved through resolution,
   preparation and execution; distribution reference and provenance remain
   distinct.

## Review slices

| Slice | Scope | Out of scope |
| --- | --- | --- |
| Acquisition capability and explicit pull (#1470) | `ContainerStore.acquire`, independent owner-bound issuance, explicit `ww pull --host`, Host-configured acquisition boundaries | Cache size/eviction policy, prepared stores, automatic preparation, transparent `ww run` |
| Host cache management | Shared content-deduplicated cache capacity, bounded concurrent acquisitions, LRU eviction, active-workload protection, user attribution | Per-user quotas and bandwidth limits, prepared-store policy |
| Runtime preparation and transparent run | On-demand preparation of authorized images, prepared-result cache under resource limits, missing/unprepared outcome, transparent `ww run` acquisition without retry on denial | Registry/repository allowlists, per-user quotas and bandwidth limits |

## Acquisition slice boundaries

- `ContainerStore.acquire(source, platform)` accepts one registry reference or
  one `/ipfs/<cid>` UnixFS OCI layout for the supported `linux/arm64` profile.
  It preserves exact compressed blobs, verifies descriptor and expanded diff
  IDs, and publishes a selectable index entry only after verification.
- Existing local-pull configuration names remain the Host configuration
  convention: `WW_OCI_LAYOUT`, `WW_DEFAULT_REGISTRY`, `WW_REGISTRY_ENDPOINT`
  and the Host's content client/Kubo configuration. There is no granular
  registry or repository allowlist in this slice.
- Acquisition is attributed to the committed `UserId` bound to the capability.
  The Host cache is content-deduplicated by blob digest. Configurable capacity,
  bounded concurrency, eviction and persistent accounting are owned by the
  separate cache-management slice.
- `ww run --container` in this slice still requires an exact pinned manifest
  and performs no acquisition. Existing prepared execution remains available
  without `ContainerStore`; owning `Runtime` or an `Executor` never implies
  store access.

## Cache and execution invariants

- **Cache hits confer no authority.** Shared content-deduplicated bytes do not
  authorize execution or widen a Host boundary. Runtime rechecks the exact
  manifest/platform selection, `ExecutionCeiling`, limits and single-use
  semantics on every grant, including cache hits, and issues a fresh Executor
  bound to the committed `UserId`.
- **Attribution follows the capability and use, not the content.** Shared cache
  entries are keyed by verified identity, while each acquisition and active
  workload records the committed `UserId` of its capability owner. Alice's
  cached content does not authorize Bob or attribute Bob's use to Alice.
  Per-user quotas are deferred; owner attribution and receipt fields are not.
- **Workload protection outlives sessions and epochs.** Protection leases attach
  to actual Executor/Process ownership, not to the `ContainerStore` capability,
  session or current epoch. A retained Process can survive epoch retirement and
  credential rotation, so eviction must not destroy its prepared content and
  original owner attribution remains intact.
- **Denial is terminal for the request.** After policy or acquisition denial,
  the request ends without another grant, login path or fallback to prepared or
  local execution. An acquisition failure must not damage active workloads or
  publish a selectable partial entry.
- **Host configuration owns the boundary.** Host configuration owns acquisition
  boundaries, cache size, concurrency and eviction limits; policy output cannot
  widen them, and `availableContainerStore` must not disclose allowlist or
  boundary details. Prepared operator stores, quarantine and execution receipts
  remain separate from acquisition-cache state.
- **Staging is bounded and inert.** One staged store consumes the normal
  `LoginIssuer` grant budget and performs no network, disk or preparation I/O;
  login commit remains synchronous. Bounded concurrency, cache-write accounting,
  partial cleanup and cancellation belong to the post-commit acquisition
  operation and cache manager.

## Remaining architectural blockers

These block expanding into execution integration; they do not block the
acquisition-only slice.

1. **Authenticated container-absence outcome.** `Runtime.load` has
   `LoadOutcome.missing` only for UnixFS. Transparent `ww run` needs an
   authenticated outcome that distinguishes authorized-but-missing/unprepared
   container content from authorization denial without disclosing policy
   allowlists. Timeouts, cancellation, validation failures and denials must not
   be classified as missing or trigger acquisition retries.
2. **Prepared-cache identity versus distribution provenance.** The current
   prepared archive descriptor and paths embed the pinned distribution
   reference and top-level index digest; Linux `Store` and the macOS launcher
   check that pinned reference. The same selected manifest acquired through a
   different repository label, tag/index pin or direct manifest pin produces a
   different prepared archive. A prepared cache keyed by immutable image
   identity (selected manifest CID, platform and preparation profile) requires
   the native backends to accept manifest-addressed prepared stores while
   carrying distribution reference/index provenance separately.
3. **Dynamic native preparation contract.** The current native route binds one
   operator-provisioned prepared `Allocation`/`Job::fixed`; both native
   backends expect a pre-staged `store.tar` directory and a fixed approved
   command. Lazy Runtime preparation of Runtime-authorized images needs a
   shared contract for per-manifest prepared-store selection, command and image
   configuration approval, adapter/supervisor pins and allocation lifetime.
4. **Active-workload protection.** Linux reads and verifies `store.tar` at
   supervisor startup and no longer needs the host path afterward; macOS
   exposes the store directory to virtiofs for the VM lifetime. Cache eviction
   needs a lease or retained-path contract from the native backends so active
   workloads are protected, while uncertain cleanup or quarantine remains
   charged until verified.
5. **Host cache-management surface.** The current `LayoutCache` is a
   single-writer layout with content-deduplicated blobs and fails busy on
   contention. The cache-management slice must define Host configuration for
   maximum size and bounded concurrency, persistent LRU and user-attribution
   metadata, lease/pin accounting, and coordination of concurrent acquisitions
   without breaking atomic blobs or index publication. Per-user quotas and
   bandwidth limits remain deferred.

## Coordination

Host auth/policy owns the independent `ContainerStore` offer and owner binding.
The Linux supervisor and macOS launcher backends must agree on prepared-store
identity/provenance and active-store protection before execution integration
expands. Cache management can remain independently reviewable from acquisition
and from Runtime preparation.

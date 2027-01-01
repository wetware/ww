# Optional acquisition of a native release subset

This standalone crate uses Wetware's existing `release::auth` and
`ipfs::HttpClient`. No installer, background process or embedded IPFS node
runs here. Client-only installations skip the crate entirely. The ordinary CLI
does not call this crate; release selection, trusted metadata delivery,
revocation and installer wiring need a separate owner decision.

Call `acquire(None, ...)` for clients or skip the crate. For native execution
supply an independent keyring, release manifest and signature, current
operator approval and an existing protected cache. The manifest must include
the platform inventory and every required native asset path. Select a release
and enforce revocation before every attempt. Keep the approved metadata for
offline use. Neither the CID nor a signature alone approves native execution.

The verifier authenticates the manifest on every call. It selects only the
local ARM64 platform and requires its inventory digest to match the operator
pin. All payload paths must be present. The materializer verifies expanded
bytes and the pair on a cache hit. A miss can use an explicitly configured Kubo
endpoint and release root CID. The 30-second transfer fetches fixed paths one
at a time, with a 4 KiB inventory and a 64 MiB limit per asset. It checks each
response against the signed manifest before private staging. The materializer
then verifies the inventory and both forms of compressed and expanded files.
Retain the returned lease through teardown.

A populated private cache is sufficient for the Host materializer. An operator
may point the native profile's `fhs` at an existing installed `$HOME/.ww/fhs`
without separately staging native guest assets. Keep the cache, state, store
and profile protected and keep the operator approval and archive pin
independent of the release payload. This crate performs no VM setup or guest
preparation.

Use a dedicated installation worker with an independent resource budget.
Synchronous filesystem work and decompression can delay a Tokio task. Do not
put acquisition on the RPC executor. Do not select keys, a Kubo endpoint, a CID
or an approval from an application mount. Coordinate Kubo provisioning and
installer work with the separate installation/readiness lane; this crate only
uses an explicit HTTP API endpoint and adds no daemon lifecycle.

## Disposable development fixture

`cargo test --locked --offline` runs three tests:

- `client_only_needs_no_transport_or_directory` proves no platform check,
  cache mutation or network access without authorization.
- `signed_release_populates_cache_and_reuses_offline` builds a disposable
  signed Mac asset subset, serves it from a local mock Kubo endpoint, checks
  private cache modes and hashes, verifies a source-free offline reuse and
  proves a corrupt cached entry fails closed without network repair.
- `rejects_unapproved_metadata_and_tampered_served_bytes` rejects an
  unauthorized signature, wrong inventory approval, missing manifest path and
  tampered served bytes before cache publication.

The Mac fixture is compiled only on Apple silicon; client-only behavior runs on
all targets. These tests use development keys and do not establish release
trust, license review, revocation policy or installer integration.

For a disposable local check from this directory, supply reviewed inputs and
an existing isolated offline Kubo API. Use the complete release CID containing
`fhs/native`. Omit the last two arguments to require a cache hit. The Linux
example accepts the same archive argument for symmetry. Linux verifies the
separate OCI store at Host admission.

```sh
cargo test --locked --offline
cargo run --locked --offline --example fetch -- "$CACHE" "$KEYS" "$MANIFEST" "$SIG" \
    "$INVENTORY" "$SUPERVISOR" "$ADAPTER" "$ARCHIVE" "$API" "$CID"
```

The example only verifies and stages files. A separate release decision must
define trusted metadata delivery, update policy and operator opt-in before
wiring retrieval into an ordinary installation.

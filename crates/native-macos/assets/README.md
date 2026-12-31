# Native execution assets

Install the native subset only on an opted-in execution Host. A client or
Wasm-only installation needs zero native files. Keep the native root separate
from the application FHS. The operator selects an exact approved generation.
An application, image, FHS overlay or cached receipt cannot select a launcher.

## Package an approved generation

Use the [shared Linux build](../../native-supervisor/README.md) for both
platforms. Record the source revision, schema and lock hashes, Rust compiler,
musl linker, Cap'n Proto compiler and static library hashes. Compare both ELF
digests with the approved build receipt. Cross-check the pair in the packed
guest with `tar -xOf` and `cmp`. Use the [unpatched kernel](../kernel/README.md),
[stage zero](../guest/README.md) and [launcher recipe](../README.md).
Record the kernel tarball, config, compiler, SDK, deployment target, Swift,
Python and zlib versions. Sign the launcher **before** computing its hash.

From the repository root, use new private output paths and Python 3.11+.

```sh
umask 077
A=crates/native-macos/assets
python3 -B "$A/package.py" --linux "$BIN/ww-native-supervisor" "$BIN/native-cell" "$LINUX"
python3 -B "$A/package.py" "$OUT/vzlauncher" "$IMAGE" "$GUEST/initramfs.cpio" "$MAC"
```

The second command requires the matching `initramfs.json` beside the cpio.
Before writing either inventory, the packager rejects diagnostic observer
images and verifies the fixed newc member metadata, ownership, padding and
embedded init, supervisor and adapter digests against that receipt. Build a
separate guest for each approved store. Omit diagnostic observers for
distribution. The packager writes a single gzip member with no filename and a
zero timestamp. Compare both compressed and expanded bytes on rebuild. A
different compressor or signing timestamp can change the release hash.

| Host | Paths under the native FHS root | Materialized files |
| --- | --- | --- |
| Linux ARM64 | `native/linux-arm64/{inventory,ww-native-supervisor.gz,native-cell.gz}` | Inventory and two executables |
| Apple silicon | `native/macos-arm64/{inventory,vzlauncher}` and `native/linux-arm64/{kernel.gz,initramfs.gz}` | Inventory, launcher, kernel and cpio |

Use the versioned `inventory` inside the platform folder. The additional
top-level Mac receipt only supports the original `stage` example. Include each
distributed path under `fhs/` in the signed release checksums. Verify the
release against independent trusted keys. Separately authorize the inventory
SHA-256, supervisor and adapter SHA-256, and the prepared archive SHA-256.
Bind the image and effective Host policy to this approval. A package's own
printed checksums are insufficient. Keep the OCI archive outside the FHS.

## Host contract

Use `Platform::current()` to select a local target. Builders can stage either
target. Pass absolute paths without symlinks. Protect the cache, state, store
and their ancestors from concurrent writers, including same-account writers.
Use separate existing 0700 state and cache directories owned by the Host.
The installer can leave all FHS files at 0600. The materializer writes
executables at 0500 and other files at 0400 in the private cache.

* Linux calls `install_linux`. Hold `LinuxAssets` through child wait. Check the
  [rootless prerequisites](../../native-supervisor/README.md) before issuance.
* Apple silicon calls `verify_guest` for non-executing checks with the `host`
  feature. This can populate the cache. It verifies the store directory mode
  and owner, the single `store.tar` archive, signed bytes and exact
  entitlement. It does not test virtualization availability or Developer ID
  trust. Call `run_guest` only after admission. Give each guest an exclusive
  console path, a stable trust domain and a private state root. Keep a maximum
  of one active guest per domain. The callback runs the controlled RPC
  transaction on the Host executor. Before exec, the Host clears the
  environment and closes inherited non-CLOEXEC descriptors other than the RPC
  descriptor and standard streams.
* Enforce `MAX_WALL_MILLIS` (90 seconds) at Mac profile admission. Allow
  30 seconds for preparation, 10 seconds for connection and 140 seconds for
  the session including launch and teardown. Guest limits are 6,144 MiB and
  two vCPUs. The private store copy is bounded at 1,500 MiB. A blocking
  filesystem operation can outlast an async timeout. Retain independent
  outer limits and quarantine on an uncertain outcome.
* The worker retains the lease through launcher wait, drains up to 8 MiB
  of raw console data and reports `exited` only after exit zero. Dropping
  the caller signals cancellation without blocking the RPC executor. A drop
  gives the caller no proof of reap. Require both the worker and RPC result.
  Keep the private wait, supervisor cleanup, stream delivery and independent
  helper observation separate in qualification.

## Updates and removal

Inventory length is bounded at 4 KiB. Each representation is bounded at
64 MiB. The verifier checks the exact length and SHA-256 before use. On Mac
it also checks the fixed cpio member metadata, embedded pair and presence of
the store pin and check argument in stage zero. The signed cpio digest covers
all stage-zero bytes. Review the build to establish the behavior of that code.

On a miss the materializer stages privately and publishes `native-<sha256>`
with a no-replace rename. On every hit it rechecks the approved files without
reading the FHS. A corrupt published entry fails closed. An interrupted write
can leave an ignored `.boot-*` directory. Retry with the same approval.
Inspect abandoned staging only after excluding all users of the cache.

Stage a replacement under its own digest before selecting it. Keep the old
generation while rollback remains authorized. Roll back by reauthorizing
the previous digest and matching profile. Revoke a generation before calling
`remove`. Removal needs an exclusive nonblocking lock on the whole cache.
It retires the directory before unlinking known files. Retry an interrupted
removal with the same digest. Never reuse quarantined state as a cache.

## Development checks

```sh
cargo test --locked --manifest-path "$A/Cargo.toml" --features host
python3 -B crates/native-macos/assets/test_package.py
mkdir -m 700 "$CACHE"
cargo run --locked --manifest-path "$A/Cargo.toml" --example verify -- \
    linux-arm64 "$LINUX/fhs" "$CACHE" "$LINUX_INVENTORY" "$SUPERVISOR" "$ADAPTER"
cargo run --locked --manifest-path "$A/Cargo.toml" --features host --example verify -- \
    doctor "$MAC/fhs" "$CACHE" "$MAC_INVENTORY" "$SUPERVISOR" "$ADAPTER" "$ARCHIVE" \
    "$STORE" "$STATE" "$REFERENCE"
```

The examples release their leases on exit. Never use a printed path as a
launch authorization. For installation tests, `qualify_install.py HOST SHA256
BASELINE DESTINATION [--additional-fhs FHS]` uses a fresh HOME, a disposable
Ed25519 key, OpenSSL and the hidden `install --payload` fixture. BASELINE
contains `fhs` and `fhs-inventory.json`. Use an absent destination. A combined
payload tests installer permissions only. Keep the application mount free
of native assets during execution.

## Release gates

1. Review the provenance, license inventory and vulnerability response plan.
   Prepare corresponding Linux source, configuration and build scripts.
   Review static libseccomp redistribution and relinking requirements, Rust
   dependencies, notices and image redistribution rights before release.
2. Obtain owner approval for Developer ID Application signing, the expected
   team and designated requirement. Sign the final launcher with hardened
   runtime, secure timestamp and only the
   [virtualization entitlement](https://developer.apple.com/documentation/bundleresources/entitlements/com.apple.security.virtualization).
   Enforce signer policy in addition to the existing digest checks.
3. With separate authorization, use the approved Apple credentials and
   [notarization workflow](https://developer.apple.com/documentation/security/notarizing-macos-software-before-distribution).
   Review the result and staple a supported carrier. Test Gatekeeper online
   and offline after actual transfer and cache materialization. Check the
   final distributed bytes again before signing release metadata.
4. Verify first launch, offline reuse, update, rollback and removal on a
   standard account without developer tools, Rosetta or a separate runtime.
   Preserve quarantine attributes and system security settings. Validate the
   supported OS range and disk, permission and signing failure paths.
5. Approve release keys, rotation, freshness, revocation and platform selection.
   Integrate optional retrieval separately from the Host profile. Retain the
   [release holds](../../../doc/release-publication.md#qualification-and-holds).
   A development signature or a passing fixture grants no publication authority.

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
embedded init, supervisor and adapter digests against that receipt. The Linux
pair packager also rejects non-AArch64 or dynamically linked ELF before creating
output paths. Build a separate guest for each approved store. Omit diagnostic
observers for distribution. The packager writes a single gzip member with no
filename and a zero timestamp. Compare both compressed and expanded bytes on
rebuild. A different compressor or signing timestamp can change the release
hash.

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

## Optional acquisition

[The optional acquisition crate](../acquisition/README.md) can retrieve the
approved native FHS subset from a signed release manifest through an explicitly
configured Kubo HTTP API. It runs only with operator-supplied keys, manifest,
signature, inventory, supervisor, adapter, archive pins, CID and cache. A
client or Wasm-only installation calls nothing and acquires no guest files.
The crate has no installer or background-process integration and is not called
by the ordinary CLI.

A populated private cache satisfies Host materialization offline. The profile's
`fhs` may point to the installed `$HOME/.ww/fhs`; the operator does not manage a
VM or separately stage native guest assets. Keep the release decision,
revocation, trusted metadata delivery and optional retrieval wiring separate
from Host profile selection.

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
cargo test --locked --offline --manifest-path "$A/../acquisition/Cargo.toml"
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

For an installed-native profile fixture,
`qualify_native_install.py HOST SHA256 BASELINE NATIVE_FHS STORE_TAR DESCRIPTOR
DESTINATION` installs a disposable signed payload containing the native subset,
verifies 0600 installation, points a private profile at the installed
`$HOME/.ww/fhs`, runs the installed `ww doctor --native-profile`, verifies
private cache modes and pins, withholds the native FHS copy to check offline
cache reuse and corrupts the cache to require fail-closed refusal. It uses no
VM and no production keys. `NATIVE_FHS` is a packaged `fhs` root such as the
plain packager output; `DESCRIPTOR` is the prepared OCI descriptor JSON.

## Release gates

Maintainer inputs required before distribution qualification can complete:

1. **Provenance, licensing and vulnerability response.** Approval of the
   license inventory, notices, corresponding source/relinking materials for the
   Linux supervisor (Youki, static libseccomp and Rust dependencies), guest
   kernel source/configuration/build scripts and image redistribution rights.
   Name the vulnerability response owner and contact.
2. **Developer ID.** Owner approval and provisioning of the Apple Developer
   team, signing identity/certificate and private key in an approved signing
   environment. Approve hardened runtime, secure timestamp, only the
   [virtualization entitlement](https://developer.apple.com/documentation/bundleresources/entitlements/com.apple.security.virtualization),
   signer policy and the designated requirement. Sign the final launcher with
   that identity before computing hashes and binding release metadata.
3. **Notarization.** Approved Apple notarization credentials/profile, notarized
   launcher submission, review of the result, stapling carrier and online plus
   offline Gatekeeper transfer checks. Recheck final distributed bytes before
   signing release metadata.
4. **Standard-account operation.** Disposable clean standard macOS account(s)
   without developer tools, Rosetta or a separate runtime on the supported OS
   range and Apple silicon. Exercise quarantine-preserving transfer, first
   launch prompts, privileges, disk use, reuse, crash recovery, upgrade,
   rollback and removal, plus client-only zero-native operation.
5. **Release trust and delivery.** Approved release keyring and rotation,
   freshness, revocation and platform-selection policy; exact independent
   inventory, supervisor, adapter and archive approvals per guest; signed
   release manifest coverage of every `fhs/native` path and compressed/expanded
   pins; decision on optional acquisition delivery and installer wiring. Retain
   the [release holds](../../../doc/release-publication.md#qualification-and-holds).
   A development signature or passing fixture grants no publication authority.

# Apple silicon boot assets

The Host calls `ww_native_macos_assets::materialize` only with pins from
authenticated, operator-approved release metadata. Resolve the decision
before staging any files. A client-only Mac passes `None` and needs no FHS
download or cache. An authorization failure must block execution.

```rust
use std::{io, path::Path};
use ww_native_macos_assets::{materialize, BootAssets, Pins};

fn prepare(
    approved: Option<&Pins>,
    fhs: &Path,
    private_cache: &Path,
) -> io::Result<Option<BootAssets>> {
    materialize(approved, fhs, private_cache)
}
```

All pins contain a byte length and 32 raw SHA-256 bytes. Sign the launcher
before computing its pin. The compressed and expanded pins cover separate
representations of each Linux boot file.

| Pin | Input relative to FHS | Returned path within the release |
| --- | --- | --- |
| `launcher` | `native/macos-arm64/vzlauncher` | `vzlauncher` (0500) |
| `kernel_gzip` | `native/linux-arm64/kernel.gz` | Discarded after verification and expansion |
| `kernel` | Expanded single gzip member | `kernel` (0400) |
| `initramfs_gzip` | `native/linux-arm64/initramfs.gz` | Discarded after verification and expansion |
| `initramfs` | Expanded single gzip member | `initramfs` (0400) |

Pass absolute paths without symlinks. Use an existing, dedicated 0700 cache
owned by the Host account. A miss stages all three outputs privately, writes
at most the pinned lengths and publishes the directory with a single
no-replace rename. Every call verifies the selected files against the supplied
pins. A hit can run offline. Invalid cache entries fail closed. An interrupted
update can leave an unused temporary directory. The Host can select a previous
set only if the operator still authorizes its pins.

The Host must protect the cache and its ancestors against concurrent mutation
until the VM stops. These paths do not protect against a writer acting as the
same user. The Host owns signing policy, release compatibility, revocation,
retention, download and activation. Application overlays and cached metadata
cannot authorize new pins. The library does not check the code signature or
launch the VM.

Run `cargo test --locked --manifest-path crates/native-macos/assets/Cargo.toml`
from the repository root.
## Local packaging fixture

Use a fresh private output path on Apple silicon. The launcher must already
have its development signature. Python 3.11 or newer writes one FHS tree and
a separate text inventory with the five rows in the order below. Each row gives
name, byte length and lowercase SHA-256. The order is `vzlauncher`, `kernel`,
`kernel.gz`, `initramfs` and `initramfs.gz`. Keep the signed executable, kernel,
stage-zero, supervisor, adapter, initramfs and store digests together with
the complete generation and signing policy in the approval record.

```sh
umask 077
python3 -B crates/native-macos/assets/package.py \
    "$OUT/vzlauncher" "$IMAGE" "$OUT/initramfs.cpio" "$PACKAGE"
cat "$PACKAGE/inventory"
```

Review all five values against the independent inputs before approving the
inventory digest. The example consumes an **independently supplied** digest.
Never authorize a package from a checksum bundled with it. The example
exercises the materializer locally without granting execution authority.

```sh
mkdir -m 700 "$CACHE"
BOOT=$(cargo run --locked --manifest-path crates/native-macos/assets/Cargo.toml \
    --example stage -- "$PACKAGE/inventory" "$INVENTORY_SHA256" "$PACKAGE/fhs" "$CACHE")
```

Run the [launcher verification](../README.md#doctor) before invoking the
executable. Check offline reuse by passing a nonexistent FHS path with the
same authorized inventory and cache. Use separate package directories for
each archive and observer selection. Retain the whole approved generation
through teardown. A cache entry by itself grants no authority.

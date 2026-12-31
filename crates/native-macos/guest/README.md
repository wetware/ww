# ARM64 guest boot

The launcher supplies a read-only virtiofs share tagged `store` and passes
`ww.image=<repository>@sha256:<64 lowercase hex digits>` and `ww.epoch=<unix seconds>`.
The repository must include a slash. No configurable init path, network or
workspace mount is needed. The supervisor owns the prepared image lookup.

Linux executes `/init` as PID 1. Stage zero copies the two pinned Linux binaries
from initramfs to tmpfs, unlinks the three executable files in the original root
and moves the tmpfs mount to `/`. This lets libcontainer use ordinary
`pivot_root`. Stage zero then mounts proc and the prepared store, sets guest
time and execs the unmodified supervisor. The supervisor serves one connection
on vsock port 1024. It owns Cell cleanup and guest poweroff. On early failure
PID 1 exits and the launcher must treat the boot as failed.

## Build

Run from the repository root with the repository Rust toolchain, the
`aarch64-unknown-linux-musl` target and Python 3.11 or newer. Use a fresh private output
directory. Supply all three hashes from verified release metadata independently
of the files being packed. Verify the supervisor bundle before building.

```sh
python3 crates/native-macos/guest/build.py \
    --supervisor "$BUNDLE/bin/ww-native-supervisor" --supervisor-sha256 "$SUPERVISOR_SHA256" \
    --cell "$BUNDLE/bin/native-cell" --cell-sha256 "$CELL_SHA256" \
    --store-sha256 "$STORE_SHA256" --out "$OUT"
```

The store SHA-256 covers the complete prepared archive. Stage zero embeds
this value and passes it via `--store-sha256` to the supervisor. Build
a distinct initramfs per approved archive. No OCI bytes enter the boot set.
Do not substitute an OCI index, manifest, config or layer digest for this pin.
The shared supervisor verifies the retained archive and controls the
ephemeral per-Cell snapshot and ordinary root pivot.

The build produces `initramfs.cpio`, `initramfs.cpio.gz` and `initramfs.json`.
Record both sizes and digests in the authenticated platform manifest. The local
JSON file is a build receipt. It cannot authorize itself. The build fixes
`SOURCE_DATE_EPOCH=0`, `LC_ALL=C`, `TZ=UTC` and non-incremental Cargo, and
removes inherited Rust compiler, wrapper and release-profile overrides before
invoking Cargo. Use the same compiler, Python and zlib versions when checking
byte-for-byte reproduction. The asset packager refuses observer builds and
verifies this fixed layout and the embedded digests before writing inventory.

## Qualification

Run `cargo test --locked --manifest-path crates/native-macos/guest/Cargo.toml`
for command-line tests. Run `python3 -B -m unittest` in this directory to test
archive contents and digest rejection.

Build a separate image with `--observe` for lifecycle tests only. A guest child
waits 1 ms between samples and reports changes on the serial console. It counts
user processes including zombies, excluding itself and PID 1, plus cgroup
directories, PID 1 overlay and private snapshot mounts, and entries under the supervisor's containers,
bundles and overlays directories. PID 1 removes the empty directories on
shutdown. The observer still checks their parent. Observe nonzero counts
during a held workload, then require a final zero census in the completed
console log. Never drive control transitions from logs.
`--observe-fds` additionally samples PID 1 socket links every 500 µs.
Use this only for caller-loss diagnosis. Descriptor release cannot establish
future destruction or RPC answer reclamation.
The samples are independent of RPC, but they are non-atomic and can miss
brief states. A missing sample does not establish cleanup. Do not distribute
the instrumented image or use it for production performance measurements.

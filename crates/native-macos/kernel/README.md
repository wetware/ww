# Apple silicon guest kernel

Boot the uncompressed arm64 `Image`. For distribution, run
`gzip -n -9 -c "$SCRATCH/Image" > "$SCRATCH/kernel.gz"` and pin both
representations with their lengths and SHA-256 digests. The initramfs
supplies PID 1 and the Cell shim. The operator does not build the kernel.

## Source and configuration

The pinned source is
[Linux 6.1.196](https://cdn.kernel.org/pub/linux/kernel/v6.x/linux-6.1.196.tar.xz).
The [kernel.org support table](https://www.kernel.org/category/releases.html)
projects maintenance through December 2027 for 6.1. Staying on 6.1 allows
the stage-zero and supervisor tests to isolate changes to the launcher and
guest devices. Linux 6.12 has a longer support window and is a candidate for
the next baseline. Test the newer series before upstream ends 6.1 maintenance,
or sooner if required features or fixes are unavailable on 6.1.

The fragment starts with `allnoconfig`. Build the required devices in, including
PCI virtio, vsock, console, entropy, virtiofs for the prepared store, and
the existing block and ext4 configuration. The launcher exposes no disk. Keep namespaces,
cgroup v2 controllers, swap accounting, seccomp, overlayfs and POSIX message
queues. The supervisor mounts `/dev/mqueue` during Cell setup. No balloon
device, MMIO transport, external modules or polling patch is required.

## Build

Run on a case-sensitive filesystem with a fresh scratch path and no spaces
in the build paths. Use GNU Make 4.4.1 as `make`, Bash, shasum, tar with
xz support, flex, bison, bc and the LLVM toolchain for arm64. The reference
build used Apple clang 21 and LLVM 23.1.1 tools from the Rust 1.99.1
toolchain. On Linux, supply the usual kernel host build dependencies and
LLVM programs including `ld.lld` and `llvm-objcopy`.

Darwin also needs GNU `gdate`, `patch` and a host `elf.h`. The patch renames
a UUID type in a build utility because the macOS SDK already defines
`uuid_t`. It changes no guest source. For the reference build, set
`ELF_INCLUDE` to an absolute directory containing the
[pinned glibc header](https://raw.githubusercontent.com/bminor/glibc/66f3e9219d8f86b977d9be04ad469b5d72af0da2/elf/elf.h)
with SHA-256 `65627fa3a7e712d559e9bb58566c044a660c4b5150f49460d8b7b645b5840385`.
Use a private tool directory on PATH with `ld.lld` linked to `rust-lld`
and the `llvm-*` programs from the same toolchain.

With `ARCHIVE` set to the local tarball and `SCRATCH` to a new directory,
run from the repository root.

```sh
JOBS=4 nice -n 12 crates/native-macos/kernel/build.sh "$ARCHIVE" "$SCRATCH"
(cd "$SCRATCH" && shasum -a 256 -c SHA256SUMS)
```

The script verifies the tarball and Darwin header before extraction. It fixes
the build identity and timestamp, checks each config value and emits `Image`,
`Image.config` and `SHA256SUMS`. For a pin update, check the
[upstream receipt](https://cdn.kernel.org/pub/linux/kernel/v6.x/sha256sums.asc)
and release signature independently, update the version and digest together,
review the full Kconfig diff, then compare two fresh builds with identical
toolchains. Requalify direct boot, RPC, pivot, limits, teardown and idle shutdown
on the new digest. Keep the prior authorized image available for rollback.
The build receipt alone grants no release or execution authority.

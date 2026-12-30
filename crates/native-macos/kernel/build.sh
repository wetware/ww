#!/usr/bin/env bash
# Build the standalone, uncompressed arm64 Image. Never modify a shared tree.
set -euo pipefail

[[ $# == 2 ]] || { echo "usage: $0 linux-6.1.196.tar.xz NEW_SCRATCH_DIRECTORY" >&2; exit 2; }
here="$(cd "$(dirname "$0")" && pwd -P)"
archive=$1
jobs=${JOBS:-4}
[[ $jobs =~ ^[1-9][0-9]*$ ]] || { echo "JOBS must be a positive integer" >&2; exit 2; }

verify_sha256() {
    local actual
    actual=$(shasum -a 256 < "$1")
    [[ ${actual%% *} == "$2" ]] || { echo "$1 checksum mismatch" >&2; exit 1; }
}
verify_sha256 "$archive" b344a808ebdd09b5fe3395c21f26b11db7579f3d424e2688e49b75d93d202e5c
if [[ $(uname -s) == Darwin ]]; then
    : "${ELF_INCLUDE:?set ELF_INCLUDE to a directory with elf.h}"
    verify_sha256 "$ELF_INCLUDE/elf.h" 65627fa3a7e712d559e9bb58566c044a660c4b5150f49460d8b7b645b5840385
    HOSTCFLAGS="-I$(cd "$ELF_INCLUDE" && pwd -P)"
    export HOSTCFLAGS
fi

mkdir "$2"
scratch="$(cd "$2" && pwd -P)"
touch "$scratch/Case"
[[ ! -e "$scratch/case" ]] || { echo "Linux requires a case-sensitive filesystem" >&2; exit 1; }
src="$scratch/linux-6.1.196"
out="$scratch/out"
tar -xf "$archive" -C "$scratch"
if [[ $(uname -s) == Darwin ]]; then
    # Darwin host programs only. No driver or other target sources change.
    mkdir "$scratch/bin"
    ln -s "$(command -v gdate)" "$scratch/bin/date"
    export PATH="$scratch/bin:$PATH"
    patch -d "$src" -p1 --fuzz=0 -s < "$here/darwin-host.patch"
fi

export LC_ALL=C TZ=UTC SOURCE_DATE_EPOCH=0
export KBUILD_BUILD_TIMESTAMP='1970-01-01 00:00:00 UTC'
export KBUILD_BUILD_USER=wetware KBUILD_BUILD_HOST=wetware KBUILD_BUILD_VERSION=1
make_arm64() {
    make -C "$src" O="$out" ARCH=arm64 LLVM=1 "$@"
}
make_arm64 allnoconfig KCONFIG_ALLCONFIG="$here/arm64.config"
while IFS= read -r option; do
    [[ $option == CONFIG_*=* ]] || continue
    grep -Fxq "$option" "$out/.config" || { echo "Kconfig rejected $option" >&2; exit 1; }
done < "$here/arm64.config"
make_arm64 -j"$jobs" Image
cp "$out/arch/arm64/boot/Image" "$scratch/Image"
cp "$out/.config" "$scratch/Image.config"
(cd "$scratch" && shasum -a 256 Image Image.config > SHA256SUMS && cat SHA256SUMS)

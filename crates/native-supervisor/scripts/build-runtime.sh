#!/bin/sh
# Use a provisioned arm64 Linux builder and an existing offline Cargo cache.
set -eu
root=$(CDPATH='' cd "$(dirname "$0")/../../.." && pwd -P)
target=aarch64-unknown-linux-musl
: "${MUSL_LIBS:?Set MUSL_LIBS to the directory containing static libseccomp.a}"
: "${CARGO_HOME:=$HOME/.cargo}"
: "${CARGO_TARGET_DIR:=$root/target/native-runtime}"
for path in "$CARGO_HOME" "$CARGO_TARGET_DIR" "$MUSL_LIBS" "$root"; do
    case "$path" in
        *[[:space:]]*) echo 'Use build paths without whitespace' >&2; exit 1 ;;
        /*) ;;
        *) echo "Expected an absolute build path: $path" >&2; exit 1 ;;
    esac
done
export CARGO_HOME CARGO_TARGET_DIR
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER=musl-gcc
export RUSTFLAGS="-L native=$MUSL_LIBS --remap-path-prefix=$CARGO_HOME=/cargo --remap-path-prefix=$root=/build --remap-path-prefix=$CARGO_TARGET_DIR=/target --remap-path-prefix=$MUSL_LIBS=/native"
cd "$root/crates/native-supervisor/runtime"
sha256sum Cargo.lock "$MUSL_LIBS/libseccomp.a"
rustc -Vv
cargo -V
capnp --version
cargo build --locked --offline --target "$target" --release --bins --example qualification
cd "$CARGO_TARGET_DIR/$target/release"
for name in ww-native-supervisor native-cell; do
    readelf -d "$name" > "$name.dynamic"
    if grep -q NEEDED "$name.dynamic"; then
        echo "Unexpected shared library dependency in $name" >&2
        exit 1
    fi
done
sha256sum ww-native-supervisor native-cell examples/qualification

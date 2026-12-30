#!/bin/sh
# Run from the qualification workspace on aarch64 Linux. No install step.
set -eu
version=2.5.5
digest=248a2c8a4d9b9858aa6baf52712c34afefcf9c9e94b76dce02c1c9aa25fb3375
out="$PWD/third_party/musl-libs"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
mkdir -p "$out" "$tmp/src" "$tmp/include"
curl -fsSL "https://github.com/seccomp/libseccomp/releases/download/v$version/libseccomp-$version.tar.gz" \
    -o "$tmp/release.tar.gz"
echo "$digest  $tmp/release.tar.gz" | sha256sum -c -
tar xzf "$tmp/release.tar.gz" -C "$tmp/src" --strip-components=1
# Supply only the Linux UAPI headers missing from musl-gcc's search path.
ln -s /usr/include/linux "$tmp/include/linux"
ln -s /usr/include/asm-generic "$tmp/include/asm-generic"
ln -s /usr/include/aarch64-linux-gnu/asm "$tmp/include/asm"
cd "$tmp/src"
./configure --host=aarch64-linux-musl CC=musl-gcc CFLAGS="-O2 -I$tmp/include" \
    --disable-shared --enable-static --disable-python --disable-benchmark
make -j2
cp src/.libs/libseccomp.a "$out/libseccomp.a"
sha256sum "$out/libseccomp.a"

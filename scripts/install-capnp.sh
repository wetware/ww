#!/usr/bin/env bash
# cross passes its target triple as an argument. The compiler runs on the build host.
set -euo pipefail

prefix=${CAPNP_INSTALL_PREFIX:-/usr/local}
source_dir=capnproto-c++-1.1.0
archive=$source_dir.tar.gz
# Debian's independently published digest for the upstream 1.1.0 source:
# https://lists.debian.org/debian-experimental-changes/2025/01/msg00004.html
sha256=07167580e563f5e821e3b2af1c238c16ec7181612650c5901330fa9a0da50939

workdir=$(mktemp -d)
trap 'rm -rf "$workdir"' EXIT
cd "$workdir"
curl -fsSL "https://capnproto.org/$archive" -o "$archive"
if command -v sha256sum >/dev/null; then
    printf '%s  %s\n' "$sha256" "$archive" | sha256sum -c -
else
    printf '%s  %s\n' "$sha256" "$archive" | shasum -a 256 -c -
fi
tar -xzf "$archive"
cd "$source_dir"
./configure --prefix="$prefix"
make -j"$(nproc 2>/dev/null || sysctl -n hw.ncpu)"
make install

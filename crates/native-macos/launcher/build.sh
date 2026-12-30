#!/bin/bash
# Build a local development helper. The installer signs distribution bytes separately.
set -euo pipefail
cd "$(dirname "$0")"
out=${1:?pass an absolute output path}
[[ "$out" == /* && ! -e "$out" && ! -L "$out" ]] || { echo "expected new absolute output path" >&2; exit 2; }
swiftc -O -swift-version 5 -target arm64-apple-macos12.0 -framework Virtualization \
  Options.swift Session.swift main.swift -o "$out"
codesign --force --sign - --options runtime --entitlements entitlements.plist "$out"
codesign --verify --strict "$out"

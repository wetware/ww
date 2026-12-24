#!/usr/bin/env bash
# Create missing optional CID inputs in the native Cargo target directory.
#
# Root build.rs watches default-config.cid and std-namespace.cid even when
# they are absent. A missing watched input reruns build.rs and marks native
# dependents dirty on every Cargo invocation. Fast P3 invokes Cargo repeatedly
# against one warmed target, so create empty inputs after cache restoration.
# Existing files are left untouched, and release targets never run this.
set -euo pipefail

script_dir="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
repo_root="$(cd -- "$script_dir/.." && pwd)"

# Match root build.rs resolution: CARGO_TARGET_DIR is rooted at the manifest
# directory when relative, and otherwise the default native target is target/.
# P3_TARGET_DIR is the Wasm component output and must remain separate.
target_dir="${CARGO_TARGET_DIR:-}"
if [[ -z "$target_dir" ]]; then
  target_dir="$repo_root/target"
elif [[ "$target_dir" != /* ]]; then
  target_dir="$repo_root/$target_dir"
fi
mkdir -p "$target_dir"

for name in default-config.cid std-namespace.cid; do
  path="$target_dir/$name"
  # Skip every existing entry, including dangling symlinks, so populated
  # files keep their bytes and modification times.
  if [[ -e "$path" || -L "$path" ]]; then
    continue
  fi
  : >"$path"
done

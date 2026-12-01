#!/usr/bin/env bash
set -euo pipefail

script_dir="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
repo_root="$(cd -- "$script_dir/.." && pwd)"
cd "$repo_root"

target_dir="${P3_TARGET_DIR:-$repo_root/target/native-p3-fixture}"
artifact="$target_dir/wasm32-wasip3/release/native_p3_fixture.wasm"
manifest=tests/fixtures/native-p3/Cargo.toml

fixture_args=(
  --name "native P3 fixture"
  --manifest "$manifest"
  --artifact native_p3_fixture
  --allow-import wetware:transport/connection@0.2.0
  --allow-import wasi:cli/environment@0.3.0
  --allow-import wasi:cli/exit@0.3.0
  --allow-import wasi:cli/types@0.3.0
  --allow-import wasi:cli/stdin@0.3.0
  --allow-import wasi:cli/stdout@0.3.0
  --allow-import wasi:cli/stderr@0.3.0
  --allow-import wasi:cli/terminal-input@0.3.0
  --allow-import wasi:cli/terminal-output@0.3.0
  --allow-import wasi:cli/terminal-stdin@0.3.0
  --allow-import wasi:cli/terminal-stdout@0.3.0
  --allow-import wasi:cli/terminal-stderr@0.3.0
  --allow-import wasi:clocks/types@0.3.0
  --allow-import wasi:clocks/monotonic-clock@0.3.0
  --allow-import wasi:clocks/system-clock@0.3.0
  --allow-import wasi:filesystem/types@0.3.0
  --allow-import wasi:filesystem/preopens@0.3.0
)
"$script_dir/build_wasip3_component.sh" "${fixture_args[@]}" --target-dir "$target_dir"
"$script_dir/build_wasip3_component.sh" "${fixture_args[@]}" --target-dir "$target_dir/kernel" \
  --features kernel --allow-import wetware:kernel-runtime/readiness@1.0.0

selector="$(python3 "$script_dir/check_fast_selection.py" p3 "$manifest")"
WW_NATIVE_P3_FIXTURE="$artifact" \
  cargo test -p cell "$selector" --locked -- --ignored --test-threads=1

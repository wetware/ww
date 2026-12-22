#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")/../../.."
dir="${1:-target/membership-qualification}"
for mode in ordinary allocator-metrics; do
    set --
    if [[ "$mode" == allocator-metrics ]]; then
        set -- --features allocator-metrics
    fi
    scripts/build_wasip3_component.sh \
        --name membership-qualification --artifact membership_qualification \
        --manifest examples/cluster/qualification/Cargo.toml \
        --target-dir "$dir/build" --output "$dir/$mode.wasm" \
        "$@" \
        --allow-import wasi:cli/environment@0.3.0 --allow-import wasi:cli/exit@0.3.0 \
        --allow-import wasi:cli/types@0.3.0 --allow-import wasi:cli/stdin@0.3.0 \
        --allow-import wasi:cli/stdout@0.3.0 --allow-import wasi:cli/stderr@0.3.0 \
        --allow-import wasi:cli/terminal-input@0.3.0 --allow-import wasi:cli/terminal-output@0.3.0 \
        --allow-import wasi:cli/terminal-stdin@0.3.0 --allow-import wasi:cli/terminal-stdout@0.3.0 \
        --allow-import wasi:cli/terminal-stderr@0.3.0 --allow-import wasi:clocks/types@0.3.0 \
        --allow-import wasi:clocks/monotonic-clock@0.3.0 --allow-import wasi:clocks/system-clock@0.3.0
done

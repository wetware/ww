#!/bin/bash
# Opt-in regression for #1250. Run with Rust 1.99.1, Cap'n Proto 1.1.0,
# Python 3, Ruby and Git history containing the IPv4/IPv6 schema transition.
# Usage: bash tests/test_stdlib_cache_restore.sh /absolute/path/to/scratch
# The script retains logs and build directories in a new directory under scratch.
# Set CARGO_NET_OFFLINE=true to use an already populated Cargo home.
set -euo pipefail

scratch=$(mktemp -d "${1:?pass an absolute evidence directory}/restore.XXXXXX")
root="$scratch/checkout"
repo=$(cd "$(dirname "$0")/.." && pwd)
new=7b6c68cf34fc526115cab58b209dc853d4093c19
old=$(git -C "$repo" rev-parse "$new^")
unset CARGO_TARGET_DIR CARGO_BUILD_TARGET_DIR CARGO_BUILD_BUILD_DIR
export CARGO_INCREMENTAL=0 CARGO_TERM_COLOR=never
export CARGO_LOG=cargo::compiler::fingerprint=trace
printf 'Replay directory %s\n' "$scratch"

# Exercise the workflow's actual command block so the replay detects a missing
# or ineffective correction in that workflow.
ruby -ryaml -e '
  workflow = YAML.safe_load(File.read(ARGV.fetch(0)))
  steps = workflow.fetch("jobs").fetch("test-stdlib").fetch("steps")
  step = steps.find { |entry| entry["name"] == "Invalidate restored system bindings" }
  abort "missing unconditional invalidation" unless step && !step.key?("if")
  puts step.fetch("run")
' "$repo/.github/workflows/fast.yml" > "$scratch/invalidate.sh"

checkout() {
    mkdir -p "$1"
    git -C "$repo" archive "$2" | tar -xf - -C "$1"
    # git archive records commit time. Assign checkout time as actions/checkout does.
    find "$1" -type f -exec touch {} +
}

run() {
    local manifest=$1 label=$2
    (cd "$root"; /usr/bin/time -p cargo test --locked --manifest-path "$manifest") > "$scratch/$label.log" 2>&1
}

bindings() {
    local label=$1 package=$2 out
    out=$(find "$root/std/$package/target/debug/build" -path '*/system-*/out/discovery_capnp.rs')
    [[ -f "$out" ]]
    local destination="$scratch/$label-$package"
    mkdir "$destination"
    cp "$(dirname "$out")"/*_capnp.rs "$destination/"
}

for direction in forward reverse; do
    producer=$old consumer=$new
    if [[ $direction == reverse ]]; then
        producer=$new consumer=$old
    fi

    checkout "$root" "$producer"
    run std/kernel/Cargo.toml "$direction-producer-kernel"
    # Place consumer checkout between the two producer build-script runs.
    sleep 2
    checkout "$scratch/$direction-consumer" "$consumer"
    sleep 2
    run std/status/Cargo.toml "$direction-producer-status"
    bindings "$direction-producer" status
    tar --format pax -cf "$scratch/$direction-targets.tar" -C "$root" std/kernel/target std/status/target
    mv "$root" "$scratch/$direction-producer"
    mv "$scratch/$direction-consumer" "$root"
    tar -xf "$scratch/$direction-targets.tar" -C "$root"

    python3 - "$root" > "$scratch/$direction-mtimes.txt" <<'PY'
from datetime import datetime, timezone
from pathlib import Path
import sys

root = Path(sys.argv[1])
schema = root / "capnp/discovery.capnp"
outputs = sorted(root.glob("std/*/target/debug/build/system-*/output"))
assert len(outputs) == 2, outputs
for path in [schema, *outputs]:
    print(datetime.fromtimestamp(path.stat().st_mtime, timezone.utc).isoformat(), path.relative_to(root))
kernel, status = outputs
assert kernel.stat().st_mtime_ns < schema.stat().st_mtime_ns < status.stat().st_mtime_ns
PY

    run std/kernel/Cargo.toml "$direction-restored-kernel"
    bindings "$direction-restored" kernel
    if [[ $direction == forward ]]; then
        if run std/status/Cargo.toml "$direction-stale-status"; then
            echo "expected stale bindings to fail the forward build" >&2
            exit 1
        fi
        grep -F 'unresolved import `crate::discovery_capnp::socket_address::Which`' "$scratch/$direction-stale-status.log"
    else
        run std/status/Cargo.toml "$direction-stale-status"
    fi
    bindings "$direction-stale" status
    diff -qr "$scratch/$direction-producer-status" "$scratch/$direction-stale-status"

    # capnp is a compiled dependency that must survive both package cleans.
    deps=("$root"/std/{kernel,status}/target/debug/deps/libcapnp-*.rlib)
    [[ ${#deps[@]} -eq 2 && -f ${deps[0]} && -f ${deps[1]} ]]
    touch -r "${deps[0]}" "$scratch/$direction-kernel.mtime"
    touch -r "${deps[1]}" "$scratch/$direction-status.mtime"
    (cd "$root"; bash -e "$scratch/invalidate.sh") > "$scratch/$direction-invalidate.log" 2>&1
    for package in kernel status; do
        run "std/$package/Cargo.toml" "$direction-corrected-$package"
        bindings "$direction-corrected" "$package"
        for dep in "$root/std/$package"/target/debug/deps/libcapnp-*.rlib; do
            marker="$scratch/$direction-$package.mtime"
            [[ -f "$dep" && ! "$dep" -nt "$marker" && ! "$marker" -nt "$dep" ]]
        done
        run "std/$package/Cargo.toml" "$direction-repeat-$package"
        bindings "$direction-repeat" "$package"
        mv "$root/std/$package/target" "$scratch/$direction-corrected-target-$package"
        run "std/$package/Cargo.toml" "$direction-clean-$package"
        bindings "$direction-clean" "$package"
        diff -qr "$scratch/$direction-corrected-$package" "$scratch/$direction-clean-$package"
        diff -qr "$scratch/$direction-repeat-$package" "$scratch/$direction-clean-$package"
    done
    diff -qr "$scratch/$direction-restored-kernel" "$scratch/$direction-clean-kernel"
    if cmp -s "$scratch/$direction-stale-status/discovery_capnp.rs" "$scratch/$direction-clean-status/discovery_capnp.rs"; then
        echo "stale output unexpectedly matches the clean schema" >&2
        exit 1
    fi
    mv "$root" "$scratch/$direction-verified"
done
printf 'Replay passed. Evidence in %s\n' "$scratch"

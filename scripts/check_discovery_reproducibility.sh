#!/usr/bin/env bash
# Build the production discovery component twice into independent clean target
# directories with the pinned toolchain and require byte-identical output.
set -euo pipefail

script_dir="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
repo_root="$(cd -- "$script_dir/.." && pwd)"
cd "$repo_root"

work="$(mktemp -d "${TMPDIR:-/tmp}/ww-discovery-repro.XXXXXX")"
cleanup() {
  status=$?
  if [[ $status -ne 0 ]]; then
    for log in "$work"/*.log; do
      [[ -f "$log" ]] || continue
      echo "--- $log" >&2
      tail -50 "$log" >&2
    done
  fi
  rm -rf "$work"
  exit "$status"
}
trap cleanup EXIT

for label in a b; do
  make --no-print-directory discovery-cell \
    P3_TARGET_DIR="$work/$label" > "$work/$label.log" 2>&1
  cp std/discovery/bin/discovery.wasm "$work/$label.wasm"
done

if ! cmp -s "$work/a.wasm" "$work/b.wasm"; then
  echo "discovery component builds differ" >&2
  python3 - "$work/a.wasm" "$work/b.wasm" <<'PY'
import hashlib
import sys
from pathlib import Path
for path in sys.argv[1:]:
    print(hashlib.sha256(Path(path).read_bytes()).hexdigest(), path, file=sys.stderr)
PY
  exit 1
fi

python3 - "$work/a.wasm" <<'PY'
import hashlib
import sys
from pathlib import Path
digest = hashlib.sha256(Path(sys.argv[1]).read_bytes()).hexdigest()
print(f"discovery component reproducible with pinned toolchain: {digest}")
PY

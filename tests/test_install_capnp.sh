#!/usr/bin/env bash
# A corrupt download must fail verification before the installer calls tar.
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
mkdir "$tmp/bin"
cat > "$tmp/bin/curl" <<'STUB'
#!/usr/bin/env bash
while [[ $# -gt 0 ]]; do
    if [[ $1 == -o ]]; then
        printf 'corrupt download\n' > "$2"
        exit 0
    fi
    shift
done
exit 1
STUB
cat > "$tmp/bin/tar" <<'STUB'
#!/usr/bin/env bash
touch "$TAR_CALLED"
exit 1
STUB
chmod +x "$tmp/bin/curl" "$tmp/bin/tar"

if LC_ALL=C PATH="$tmp/bin:$PATH" TAR_CALLED="$tmp/tar-called" \
    CAPNP_INSTALL_PREFIX="$tmp/prefix" bash "$root/scripts/install-capnp.sh" > "$tmp/log" 2>&1; then
    echo "installer accepted a corrupt archive" >&2
    exit 1
fi
grep -F 'capnproto-c++-1.1.0.tar.gz: FAILED' "$tmp/log"
test ! -e "$tmp/tar-called"

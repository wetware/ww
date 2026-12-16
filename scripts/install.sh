#!/bin/sh
# Parse the complete installer before starting a piped installation.
{
# Independently distributed installer. Review these discovery and verifier
# values together when qualifying a release. Never load them from the release tree.
BOOTSTRAP_CID=bafybeihdekx4kiimojt7l3qcl52xwrwiuukst4556ongnacbo4ulj4aqpi
R2_VERIFIER_CID=bafybeid4hrm4ydmvwbqcolng7eyztrlhmyen4bey47gzizkcmxonobdz5a
# Populate this independent root and the four platform pins together after
# verifier qualification. An unset pin disables only schema 2 installations.
INVENTORY_VERIFIER_CID=
RELEASE_IPNS=k51qzi5uqu5dgbw6eyddak3ozm2p2zwet8skgn8qzbwzb90d5obsnnwimvp14i
BOOTSTRAP_KEY=MCowBQYDK2VwAyEAwZP5U1kng72CiZOgyDgkv8hiAshVDNxsf7PAunCO1EY=
set -eu
export LC_ALL=C

RELEASE_CID=""
RECOVER=false
RECOVERY_TIMEOUT_SECS=""
BOOTSTRAP_IPFS_URL=${IPFS_API:-http://localhost:5001}
KEYS_EXPLICIT=false
TRUSTED_RELEASE_KEYS=/etc/wetware/release-keys
VERIFY_MANIFEST=""
VERIFY_SIGNATURE=""
OPENSSL=""
WW_HOME="${HOME}/.ww"
# The cleanup trap owns only directories created by this invocation.
WW_TMPDIR=""
KUBO_WORKER_PID=""
KUBO_INPUT=/dev/null

# --- TTY detection & output helpers ---

# Kubo owns live transfer output. Each shell message ends on its own line.
show_progress=false
if [ -t 2 ] && [ "${TERM:-dumb}" != dumb ] && [ -z "${NO_COLOR+x}" ]; then
  # Kubo truncates the rate and percentage when its counters fill the row.
  size=$(stty size <&2 2>/dev/null) || size=""
  columns=${size##* }
  case "$columns" in
    ''|*[!0-9]*) ;;
    *) if [ "$columns" -ge 64 ]; then show_progress=true; fi ;;
  esac
fi
if ! "$show_progress"; then
  # Kubo's diagnostic logger selects color independently of its transfer bar.
  case "${GOLOG_LOG_FMT:-${IPFS_LOGGING_FMT:-}}" in
    json) ;;
    *) export GOLOG_LOG_FMT=nocolor ;;
  esac
fi

status() {
  if "$show_progress"; then
    # The tab aligns text after either a one- or two-column heading icon.
    printf '%s\t%s\n' "$1" "$2" >&2
  else
    printf '%s\n' "$2" >&2
  fi
}

die() {
  printf 'Error: %s\n' "$1" >&2
  shift
  for line in "$@"; do
    printf '  %s\n' "$line" >&2
  done
  exit 1
}

cleanup() {
  if [ -n "$KUBO_WORKER_PID" ]; then
    kill -TERM "$KUBO_WORKER_PID" 2>/dev/null || :
    wait "$KUBO_WORKER_PID" 2>/dev/null || :
  fi
  rm -rf "${WW_TMPDIR:-}"
}
trap cleanup EXIT
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM

# Limit each Kubo response while streaming it to its private destination.
# The shell can interrupt wait and terminate the worker and its Kubo process group.
fetch_bounded() {
  transfer_limit=$1
  shift
  python3 -I - "$transfer_limit" "$KUBO_INPUT" "$$" "$@" <<'PYTHON' &
import os
import selectors
import signal
import subprocess
import sys
import time

limit, input_path, parent = int(sys.argv[1]), sys.argv[2], int(sys.argv[3])
total_seconds = 300
idle_seconds = 30

cancelled = 0

def cancel(signum, frame):
    global cancelled
    cancelled = signum

for sig in (signal.SIGTERM, signal.SIGHUP, signal.SIGINT):
    signal.signal(sig, cancel)

start = time.monotonic()
idle_until = start + idle_seconds
with open(input_path, "rb") as source, selectors.DefaultSelector() as selector:
    command = subprocess.Popen(["ipfs", *sys.argv[4:]], stdin=source,
                               stdout=subprocess.PIPE, start_new_session=True)
    try:
        selector.register(command.stdout, selectors.EVENT_READ)
        received = 0
        while True:
            if cancelled:
                sys.exit(128 + cancelled)
            if os.getppid() != parent:
                sys.exit("Installer stopped during Kubo transfer")
            now = time.monotonic()
            if now >= start + total_seconds:
                sys.exit("Kubo transfer exceeded total deadline")
            if now >= idle_until:
                sys.exit("Kubo transfer exceeded no-progress deadline. Check that the IPFS daemon is running and connected, and that the content is available.")
            timeout = min(start + total_seconds - now, idle_until - now, 1)
            # A command can close stdout before exiting or stall after EOF.
            if not selector.get_map():
                try:
                    sys.exit(command.wait(timeout=timeout))
                except subprocess.TimeoutExpired:
                    continue
            if not selector.select(timeout):
                continue
            data = os.read(command.stdout.fileno(), min(65536, limit - received + 1))
            if not data:
                selector.unregister(command.stdout)
                continue
            received += len(data)
            if received > limit:
                sys.exit("Kubo response exceeds byte limit")
            sys.stdout.buffer.write(data)
            idle_until = time.monotonic() + idle_seconds
    finally:
        try:
            os.killpg(command.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
        command.stdout.close()
        command.wait()
PYTHON
  KUBO_WORKER_PID=$!
  kubo_result=0
  wait "$KUBO_WORKER_PID" || kubo_result=$?
  KUBO_WORKER_PID=""
  return "$kubo_result"
}

# Fetch the wire record through the configured Kubo CLI. Inspect it with the
# local Kubo executable in a private, empty repo path, without a daemon.
discover_release() {
  fetch_bounded 10240 name get "$RELEASE_IPNS" > "$WW_TMPDIR/ipns-record" \
    || die "Cannot fetch ww-release. Check Kubo connectivity and support for ipfs name get."
  [ -s "$WW_TMPDIR/ipns-record" ] && [ "$(wc -c < "$WW_TMPDIR/ipns-record")" -le 10240 ] \
    || die "Invalid ww-release IPNS record size"
  KUBO_INPUT="$WW_TMPDIR/ipns-record" IPFS_PATH="$WW_TMPDIR/inspect-repo" fetch_bounded 131072 --offline name inspect \
    --verify="$RELEASE_IPNS" --dump=false --enc=json \
    > "$WW_TMPDIR/ipns-inspection" || die "Cannot inspect ww-release IPNS record"

  # A successful inspect command can report an invalid signature or expired
  # record. Read the verdict and target from the same local inspection.
  python3 -I - "$RELEASE_IPNS" "$WW_TMPDIR/ipns-inspection" > "$WW_TMPDIR/discovered-cid" <<'PY' || die "Invalid ww-release IPNS record or release CID"
import json
import re
import sys

with open(sys.argv[2], encoding="utf-8") as inspection:
    result = json.load(inspection)
verdict = result["Validation"]
if verdict["Valid"] is not True or verdict["Name"] != sys.argv[1]:
    sys.exit(1)
# CIDv1, DAG-PB, SHA-256 with a 32-byte digest, canonical lowercase base32.
target = re.fullmatch(r"/ipfs/(bafybei[a-h][a-z2-7]{50}[aeimquy4])", result["Entry"]["Value"])
if target is None:
    sys.exit(1)
print(target[1])
PY
}

# --- Parse arguments ---
while [ $# -gt 0 ]; do
  case "$1" in
    --release)
      if [ $# -lt 2 ] || [ -z "$2" ]; then
        die "--release requires a CID argument"
      fi
      RELEASE_CID="$2"; shift 2 ;;
    --recover) RECOVER=true; shift ;;
    --trusted-release-keys|--verify-manifest|--signature|--ipfs-url|--timeout-secs)
      [ $# -ge 2 ] && [ -n "$2" ] || die "$1 requires an argument"
      case "$2" in --*) die "$1 requires an argument" ;; esac
      case "$1" in
        --trusted-release-keys) TRUSTED_RELEASE_KEYS=$2; KEYS_EXPLICIT=true ;;
        --verify-manifest) VERIFY_MANIFEST=$2 ;;
        --signature) VERIFY_SIGNATURE=$2 ;;
        --ipfs-url) BOOTSTRAP_IPFS_URL=$2 ;;
        --timeout-secs) RECOVERY_TIMEOUT_SECS=$2 ;;
      esac
      shift 2 ;;
    --help)
      echo "Usage: install.sh [--release CID] [--ipfs-url URL] [--trusted-release-keys FILE]"
      echo "       install.sh --recover --timeout-secs N [--release CID] [--ipfs-url URL] [--trusted-release-keys FILE]"
      echo "       install.sh --verify-manifest FILE --signature FILE [--trusted-release-keys FILE]"
      echo "  Trust keys: --trusted-release-keys FILE or /etc/wetware/release-keys"
      echo "  --release  Install a specific release by immutable CID"
      echo "  Without --release, discover the release from the signed ww-release IPNS record."
      echo "  Only this mode uses the embedded R1 key when no keyring is configured."
      echo "  --recover  Recover only the pending native Host transaction"
      echo "  --ipfs-url Native installation/recovery Kubo HTTP endpoint (default: IPFS_API or http://localhost:5001)"
      echo "  --timeout-secs Positive native recovery operation budget; required with --recover"
      exit 0
      ;;
    *) die "Unknown option: $1" ;;
  esac
done

# Match verify_strict small-order rejection. These are the compressed Y
# coordinates in curve25519-dalek EIGHT_TORSION, plus field aliases p and p+1.
reject_weak_point() {
  point_hex=$1
  point_prefix=${point_hex%??}
  point_last=${point_hex#"$point_prefix"}
  point_y="$point_prefix$(printf '%02x' "$((0x$point_last & 127))")"
  case "$point_y" in
    0000000000000000000000000000000000000000000000000000000000000000|\
    0100000000000000000000000000000000000000000000000000000000000000|\
    26e8958fc2b227b045c3f489f2ef98f0d5dfac05d3c63339b13802886d53fc05|\
    c7176a703d4dd84fba3c0b760d10670f2a2053fa2c39ccc64ec7fd7792ac037a|\
    ecffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff7f|\
    edffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff7f|\
    eeffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff7f)
      die "Weak Ed25519 release point" ;;
  esac
}

# Authenticate exact bytes before parsing any checksum. This verification mode
# also serves the publisher; the downloaded installer is never a trust anchor.
try_openssl() {
  candidate=$1
  [ -x "$candidate" ] || return 1
  found_openssl=true
  version=$("$candidate" version 2>/dev/null) || return 1
  case "$version" in 'OpenSSL '*) version=${version#OpenSSL } ;; *) return 1 ;; esac
  major=${version%%.*}
  case "$major" in ''|*[!0-9]*) return 1 ;; esac
  [ "$major" -ge 3 ] 2>/dev/null || return 1
  printf '%s' 'MCowBQYDK2VwAyEAPUAXw+hDiVqStwqnTRt+vJyYLM8uxJaMwM1V8Sr0Zgw=' \
    | "$candidate" base64 -d -A > "$WW_TMPDIR/probe-key" || return 1
  printf '%s' 'kqAJqfDUyrhyDoILX2QlQKKye1QWUD+Ps3YiI+vbadoIWsHkPhWZbkWPNhPQ8R2MOHsurrQwKu6wDSkWErsMAA==' \
    | "$candidate" base64 -d -A > "$WW_TMPDIR/probe-signature" || return 1
  printf '\162' > "$WW_TMPDIR/probe-message"
  "$candidate" pkeyutl -verify -pubin -keyform DER -inkey "$WW_TMPDIR/probe-key" \
    -rawin -in "$WW_TMPDIR/probe-message" -sigfile "$WW_TMPDIR/probe-signature" >/dev/null 2>&1 || return 1
  printf '\163' > "$WW_TMPDIR/probe-message"
  if "$candidate" pkeyutl -verify -pubin -keyform DER -inkey "$WW_TMPDIR/probe-key" \
    -rawin -in "$WW_TMPDIR/probe-message" -sigfile "$WW_TMPDIR/probe-signature" >/dev/null 2>&1; then
    return 1
  fi
  OPENSSL=$candidate
}

select_openssl() {
  found_openssl=false
  remaining_path=$PATH:
  while [ -n "$remaining_path" ]; do
    directory=${remaining_path%%:*}
    remaining_path=${remaining_path#*:}
    [ -n "$directory" ] || directory=.
    if try_openssl "$directory/openssl"; then break; fi
  done
  if [ -z "$OPENSSL" ] && command -v brew >/dev/null 2>&1; then
    brew_prefix=$(brew --prefix openssl@3 2>/dev/null) || brew_prefix=""
    if [ -n "$brew_prefix" ]; then try_openssl "$brew_prefix/bin/openssl" || :; fi
  fi
  if [ -z "$OPENSSL" ]; then
    for candidate_path in /opt/homebrew/opt/openssl@3/bin/openssl /usr/local/opt/openssl@3/bin/openssl; do
      if try_openssl "$candidate_path"; then break; fi
    done
  fi
  [ -n "$OPENSSL" ] && return 0
  if "$found_openssl"; then
    die "Incompatible OpenSSL. Wetware needs OpenSSL 3 or later with Ed25519 verification." \
      "Put a compatible openssl on PATH and rerun the installer."
  fi
  die "OpenSSL not found." \
    "Install OpenSSL 3 or later with Ed25519 support, add its bin directory to PATH and rerun the installer."
}

verify_manifest() {
  manifest=$1
  signature=$2
  [ -f "$manifest" ] && [ -s "$manifest" ] || die "Missing release manifest"
  [ "$(wc -c < "$manifest")" -le 1048576 ] || die "Release manifest exceeds 1 MiB"
  [ -f "$signature" ] && [ "$(wc -c < "$signature")" -eq 64 ] || die "Missing or malformed Ed25519 signature"
  [ -f "$TRUSTED_RELEASE_KEYS" ] || die "Provision trusted release keys independently: $TRUSTED_RELEASE_KEYS"
  # Some awk implementations discard NUL bytes. Reject non-ASCII input before
  # awk so the shell and native parsers interpret identical manifest bytes.
  tr -cd '\12\40-\176' < "$manifest" > "$WW_TMPDIR/ascii-manifest"
  cmp -s "$manifest" "$WW_TMPDIR/ascii-manifest" || die "Manifest must contain printable ASCII and LF only"
  # Snapshot local trust into the private staging directory. A release cannot
  # supply or override this file. Limit rotation overlap to two keys.
  [ "$(wc -c < "$TRUSTED_RELEASE_KEYS")" -le 122 ] || die "Invalid release keyring size"
  cp "$TRUSTED_RELEASE_KEYS" "$WW_TMPDIR/trusted-keys"
  tr -cd '\12\40-\176' < "$WW_TMPDIR/trusted-keys" > "$WW_TMPDIR/ascii-keys"
  cmp -s "$WW_TMPDIR/trusted-keys" "$WW_TMPDIR/ascii-keys" || die "Malformed release keyring"
  awk '
    length($0) != 60 || $0 !~ /^MCowBQYDK2VwAyEA[A-Za-z0-9+\/]+=$/ || seen[$0]++ { exit 1 }
    END { if (NR < 1 || NR > 2) exit 1 }
  ' "$WW_TMPDIR/trusted-keys" || die "Malformed release keyring"
  [ "$(tail -c 1 "$WW_TMPDIR/trusted-keys" | od -An -tu1 | tr -d ' ')" = 10 ] || die "Keyring must end with LF"
  signature_r=$(od -An -N32 -v -tx1 "$signature" | tr -d ' \n')
  reject_weak_point "$signature_r"
  authenticated=false
  while IFS= read -r key; do
    printf '%s' "$key" | "$OPENSSL" base64 -d -A > "$WW_TMPDIR/key.der" || die "Malformed release key"
    canonical=$("$OPENSSL" base64 -A < "$WW_TMPDIR/key.der")
    [ "$key" = "$canonical" ] || die "Noncanonical release key"
    der_hex=$(od -An -v -tx1 "$WW_TMPDIR/key.der" | tr -d ' \n')
    reject_weak_point "${der_hex#302a300506032b6570032100}"
    if "$OPENSSL" pkeyutl -verify -pubin -keyform DER -inkey "$WW_TMPDIR/key.der" \
        -rawin -in "$manifest" -sigfile "$signature" >/dev/null 2>&1; then
      authenticated=true
    fi
  done < "$WW_TMPDIR/trusted-keys"
  "$authenticated" || die "Release manifest authentication failed"
  [ "$(tail -c 1 "$manifest" | od -An -tu1 | tr -d ' ')" = 10 ] || die "Manifest must end with LF"
  # Reject unknown digest algorithms and ambiguous paths, including entries
  # outside the selected platform. No legacy digest inference is permitted.
  awk '
    NR == 1 { if ($0 != "# sha256") exit 1; next }
    {
      hash=substr($0, 1, 64); path=substr($0, 67)
      if (length(hash) != 64 || hash ~ /[^0-9a-f]/ || substr($0,65,2) != "  " ||
          path == "" || path == "fhs" || path ~ /[^A-Za-z0-9._\/-]/ || seen[path]++) exit 1
      n=split(path, parts, "/")
      for (i=1; i<=n; i++) if (parts[i] == "" || parts[i] == "." || parts[i] == "..") exit 1
    }
    END { if (NR < 2) exit 1 }
  ' "$manifest" || die "Malformed SHA-256 release manifest"
}

# The public package builder stores the <=1 MiB manifest as one raw block.
# Bind that block to the requested root independently of Kubo before executing
# any downloaded Host. This is a flat directory membership check, not a general
# IPLD decoder or a substitute for native typed-descriptor verification.
verify_release_binding() {
  if ! fetch_bounded 2097152 block get "$RELEASE_CID" > "$WW_TMPDIR/release-root"; then
    die "Could not fetch release root block"
  fi
  [ "$(wc -c < "$WW_TMPDIR/release-root")" -le 2097152 ] \
    || die "Release root exceeds 2 MiB"
  # Encode the fixed CIDv1 / DAG-PB / SHA-256 profile locally. Comparing the
  # entire canonical string also rejects other codecs and nonzero base32 padding.
  printf '\001\160\022\040' > "$WW_TMPDIR/root-cid"
  "$OPENSSL" dgst -sha256 -binary "$WW_TMPDIR/release-root" >> "$WW_TMPDIR/root-cid" \
    || die "Could not hash release root"
  od -An -v -tu1 "$WW_TMPDIR/root-cid" > "$WW_TMPDIR/root-cid-bytes" \
    || die "Could not read release root CID"
  actual_cid=$(awk '
    BEGIN { alphabet="abcdefghijklmnopqrstuvwxyz234567"; printf "b" }
    { for (i=1; i<=NF; i++) {
        bits+=8; value=value*256+$i
        while (bits>=5) {
          bits-=5; scale=2^bits
          printf "%s", substr(alphabet, int(value/scale)+1, 1)
          value%=scale
        }
      }
    }
    END { if (bits) printf "%s", substr(alphabet, value*2^(5-bits)+1, 1) }
  ' "$WW_TMPDIR/root-cid-bytes") || die "Could not encode release root CID"
  [ "$actual_cid" = "$RELEASE_CID" ] || die "Release root CID mismatch"
  "$OPENSSL" dgst -sha256 -binary "$WW_TMPDIR/CHECKSUMS.txt" > "$WW_TMPDIR/manifest-digest" \
    || die "Could not hash release manifest"
  manifest_digest=$(od -An -v -tx1 "$WW_TMPDIR/manifest-digest" | tr -d ' \n')
  od -An -v -tu1 "$WW_TMPDIR/release-root" > "$WW_TMPDIR/root-bytes" \
    || die "Could not read release root"
  # Accept only the producer profile: sorted unique ASCII names, canonical
  # length varints, exact Hash/Name/Tsize fields, and plain-directory Data.
  # Save the direct descriptor link for comparison with the signed binding.
  awk -v digest="$manifest_digest" -v size="$(wc -c < "$WW_TMPDIR/CHECKSUMS.txt")" '
    function fail() { exit 1 }
    function number(end,    value,scale,b,count) {
      value=0; scale=1
      for (count=1; count<=4; count++) {
        if (pos>end) fail()
        b=bytes[pos++]; value+=(b%128)*scale
        if (value>2097152) fail()
        if (b<128) { if (count>1 && b==0) fail(); return value }
        scale*=128
      }
      fail()
    }
    function field(tag,end,    field_length) {
      if (pos>end || bytes[pos++]!=tag) fail()
      field_length=number(end)
      if (field_length>end-pos+1) fail()
      return pos+field_length-1
    }
    # Validate u64 Tsize without rounding large values in awk. Only a small
    # raw manifest size is interpreted; unrelated artifact sizes stay opaque.
    function tsize(end,    count,b,value,scale) {
      value=0; scale=1
      for (count=1; count<=10; count++) {
        if (pos>end) fail()
        b=bytes[pos++]
        if (count==10 && b>1) fail()
        if (count<=4) { value+=(b%128)*scale; scale*=128 }
        if (b<128) {
          if (count>1 && b==0) fail()
          return count<=4 ? value : -1
        }
      }
      fail()
    }
    { for (i=1; i<=NF; i++) bytes[++total]=$i }
    END {
      pos=1
      while (pos<=total) {
        if (bytes[pos]==10) {
          if (data++) fail()
          data_end=field(10,total)
          if (data_end!=pos+1 || bytes[pos]!=8 || bytes[pos+1]!=1) fail()
          pos+=2
          if (links && pos<=total) fail()
        } else {
          if (++links>1024) fail()
          end=field(18,total)
          hash_end=field(10,end); hash=""
          if (hash_end-pos+1!=36 || bytes[pos]!=1 || bytes[pos+2]!=18 || bytes[pos+3]!=32 ||
              (bytes[pos+1]!=85 && bytes[pos+1]!=112 && bytes[pos+1]!=113)) fail()
          while (pos<=hash_end) hash=hash sprintf("%02x",bytes[pos++])
          name_end=field(18,end); name=""
          while (pos<=name_end) {
            if (bytes[pos]<32 || bytes[pos]>126) fail()
            name=name sprintf("%c",bytes[pos++])
          }
          if (name=="" || name=="." || name==".." || name~/[^A-Za-z0-9._-]/ ||
              ("x" name)<=("x" previous)) fail()
          previous=name
          if (pos>end || bytes[pos++]!=24) fail()
          link_size=tsize(end)
          if (pos!=end+1) fail()
          if (name=="CHECKSUMS.txt") {
            if (hash!="01551220" digest || link_size!=size) fail()
            matched=1
          }
          if (name=="release-descriptor") print hash, link_size
        }
      }
      if (data!=1 || !matched) fail()
    }
  ' "$WW_TMPDIR/root-bytes" > "$WW_TMPDIR/descriptor-link" || die "Invalid release root or manifest binding"
}

if ! "$RECOVER" && [ -n "$RECOVERY_TIMEOUT_SECS" ]; then
  die "--timeout-secs requires --recover"
fi

if "$RECOVER"; then
  [ -z "$VERIFY_MANIFEST" ] && [ -z "$VERIFY_SIGNATURE" ] \
    || die "cannot combine --recover with manifest verification"
  [ -n "$RECOVERY_TIMEOUT_SECS" ] \
    || die "--recover requires a positive --timeout-secs N before recovery transport or mutation"
  # Compare decimal text without shell overflow or floating-point rounding.
  printf '%s\n' "$RECOVERY_TIMEOUT_SECS" | awk '
    /^[0-9]+$/ {
      value=$0; sub(/^0+/, "", value)
      if (value != "" && (length(value)<10 ||
          (length(value)==10 && "x" value <= "x4294967295"))) valid=1
    }
    END { exit !(NR == 1 && valid) }
  ' || die "--timeout-secs requires a positive unsigned 32-bit integer"
  [ -d "$WW_HOME" ] && [ ! -L "$WW_HOME" ] \
    && [ -f "$WW_HOME/host-upgrade.json" ] && [ ! -L "$WW_HOME/host-upgrade.json" ] \
    || die "Recovery requires a pending Host upgrade in a regular host-upgrade.json file."
  # This locator grants no authority. The native recovery entry point checks
  # the authenticated release against the exact pending generation under lock.
  # Accept only the compact JSON emitted by InstalledRelease. Fail closed on
  # alternative encodings instead of adding a second general JSON parser.
  if [ -z "$RELEASE_CID" ]; then
    pointer="$WW_HOME/installed-release.json"
    [ -f "$pointer" ] && [ ! -L "$pointer" ] \
      || die "Recovery release locator is unavailable; supply --release CID for the recorded generation."
    pointer_size=$(wc -c < "$pointer")
    [ "$pointer_size" -le 1024 ] \
      || die "Recovery release locator is invalid; supply --release CID for the recorded generation."
    pointer_value=$(cat "$pointer")
    [ "${#pointer_value}" -eq "$pointer_size" ] \
      || die "Recovery release locator is noncanonical; supply --release CID for the recorded generation."
    RELEASE_CID=$(printf '%s' "$pointer_value" | sed -n 's/^{"version":1,"release":"\([A-Za-z0-9][A-Za-z0-9]*\)"}$/\1/p')
    [ -n "$RELEASE_CID" ] && [ "$pointer_value" = "{\"version\":1,\"release\":\"$RELEASE_CID\"}" ] \
      || die "Recovery release locator is invalid; supply --release CID for the recorded generation."
  fi
fi

if [ -n "$VERIFY_MANIFEST" ] || [ -n "$VERIFY_SIGNATURE" ]; then
  [ -n "$VERIFY_MANIFEST" ] && [ -n "$VERIFY_SIGNATURE" ] && [ -z "$RELEASE_CID" ] || die "Verification requires manifest and signature only"
  WW_TMPDIR=$(mktemp -d)
  select_openssl
  verify_manifest "$VERIFY_MANIFEST" "$VERIFY_SIGNATURE"
  exit 0
fi

if [ -n "$RELEASE_CID" ]; then
  printf '%s\n' "$RELEASE_CID" | awk '
    length($0) == 59 && /^bafybei[a-z2-7]+$/ { valid=1 }
    END { exit !(NR == 1 && valid) }
  ' || die "--release requires one canonical CIDv1 DAG-PB SHA-256 release root, without a path or query."
elif [ -e "$WW_HOME/release-consumer" ] || [ -L "$WW_HOME/release-consumer" ]; then
  die "Existing release consumer state requires native channel verification. Use ww upgrade --check."
fi

# --- Detect platform ---
OS="$(uname -s)"
case "$OS" in
  Linux)  OS_NAME="linux" ;;
  Darwin) OS_NAME="macos" ;;
  *) die "Unsupported OS: $OS" "Supported: Linux, macOS" ;;
esac

ARCH="$(uname -m)"
case "$ARCH" in
  x86_64|amd64)  ARCH_NAME="x86_64" ;;
  aarch64|arm64) ARCH_NAME="aarch64" ;;
  *) die "Unsupported architecture: $ARCH" "Supported: x86_64, aarch64" ;;
esac

# Check local prerequisites before signed discovery or explicit release fetches.
WW_TMPDIR=$(mktemp -d)
select_openssl
command -v python3 >/dev/null 2>&1 || die "Python 3 not found." \
  "Install Python 3, put python3 on PATH and rerun the installer."
command -v ipfs >/dev/null 2>&1 || die "Kubo not found." \
  "Download and install Kubo from https://docs.ipfs.tech/install/command-line/#install-official-binary-distributions" \
  "Put ipfs on PATH and rerun the installer."

# Probe the configured daemon first. A working remote API needs no local repo.
if ! fetch_bounded 1048576 swarm peers >/dev/null 2>&1; then
  repo=${IPFS_PATH:-"$HOME/.ipfs"}
  if [ ! -e "$repo/config" ] && [ ! -e "$repo/api" ]; then
    die "Kubo repository is not initialized at $repo." \
      "Check IPFS_PATH. For a new repository, run: ipfs init --empty-repo" \
      "Start ipfs daemon in another terminal, wait for 'Daemon is ready' and rerun the installer."
  fi
  die "Cannot reach the Kubo daemon." \
    "Start IPFS Desktop or run ipfs daemon in another terminal." \
    "Wait for 'Daemon is ready', check ipfs swarm peers and rerun the installer."
fi

# --- Header ---
if "$RECOVER"; then
  status '⚗️' 'Recovering the recorded Host transaction...'
else
  status '⚗️' 'Installing Wetware...'
fi

# --- Select immutable release ---
expected_channel=""
if [ -z "$RELEASE_CID" ]; then
  expected_channel=$RELEASE_IPNS
  # Resolve and validate the official signed record before selecting any bytes.
  status '>' 'Resolving signed release...'
  discover_release
  RELEASE_CID=$(cat "$WW_TMPDIR/discovered-cid")
  if ! "$KEYS_EXPLICIT" && [ ! -e "$TRUSTED_RELEASE_KEYS" ] && [ ! -L "$TRUSTED_RELEASE_KEYS" ]; then
    key_directory=${TRUSTED_RELEASE_KEYS%/*}
    if [ -e "$key_directory" ] || [ -L "$key_directory" ]; then
      [ -d "$key_directory" ] && [ -x "$key_directory" ] || die "Cannot inspect $key_directory"
    fi
    TRUSTED_RELEASE_KEYS=$WW_TMPDIR/bootstrap-key
    (umask 077 && printf '%s\n' "$BOOTSTRAP_KEY" > "$TRUSTED_RELEASE_KEYS")
  fi
fi
IPFS_BASE="/ipfs/${RELEASE_CID}"

# Authenticate all staged bytes before executing the selected Host.
BIN_PATH="bin/ww/${OS_NAME}/${ARCH_NAME}/ww"
status '>' 'Verifying release manifest...'
if ! fetch_bounded 1048576 cat "${IPFS_BASE}/CHECKSUMS.txt" --progress="$show_progress" > "${WW_TMPDIR}/CHECKSUMS.txt"; then
  die "Could not fetch required CHECKSUMS.txt"
fi

if ! fetch_bounded 64 cat "${IPFS_BASE}/CHECKSUMS.txt.sig" --progress="$show_progress" > "${WW_TMPDIR}/CHECKSUMS.txt.sig"; then
  die "Could not fetch required CHECKSUMS.txt.sig"
fi
verify_manifest "${WW_TMPDIR}/CHECKSUMS.txt" "${WW_TMPDIR}/CHECKSUMS.txt.sig"
verify_release_binding
status '✓' 'Release manifest verified'

fetch_verified() {
  package_path="$1"
  staged_path="$2"
  ceiling=$3
  exact_size=""
  if [ -f "$WW_TMPDIR/artifact-budgets.json" ]; then
    exact_size=$(python3 -I -c 'import json, sys; print(json.load(open(sys.argv[1]))[sys.argv[2]]["size"])' \
      "$WW_TMPDIR/artifact-budgets.json" "$package_path") || die "Missing authenticated size for $package_path"
    [ "$exact_size" -le "$ceiling" ] || die "Authenticated payload size exceeds byte limit: $package_path"
    ceiling=$exact_size
  fi
  fetch_bounded "$ceiling" cat "${IPFS_BASE}/${package_path}" --progress="$show_progress" \
    > "$staged_path" || die "Could not fetch mandatory payload: ${package_path}"
  [ -z "$exact_size" ] || [ "$(wc -c < "$staged_path")" -eq "$exact_size" ] || die "Authenticated size mismatch: $package_path"
  [ -s "$staged_path" ] || die "Mandatory payload is empty: ${package_path}"
  expected=$(awk -v path="$package_path" '
    NR > 1 && $2 == path { count++; hash=$1 }
    END { if (count == 1) print hash; else exit 1 }
  ' "${WW_TMPDIR}/CHECKSUMS.txt") || die "Missing or duplicate SHA-256 entry: ${package_path}"
  case "$expected" in *[!0-9a-f]*|'') die "Invalid SHA-256 entry: ${package_path}" ;; esac
  [ "${#expected}" -eq 64 ] || die "Invalid SHA-256 length: ${package_path}"
  actual=$(file_sha256 "$staged_path")
  [ "$actual" = "$expected" ] || die "Checksum mismatch: ${package_path}"
}

file_sha256() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | awk '{print $1}'
  else
    shasum -a 256 "$1" | awk '{print $1}'
  fi
}

verify_descriptor() {
  fetch_verified "RELEASE-DESCRIPTOR" "$WW_TMPDIR/binding" 128 \
    || die "Cannot authenticate release descriptor binding"
  descriptor_cid=$(python3 -I - "$WW_TMPDIR" <<'PY'
import base64
from pathlib import Path
import sys

stage = Path(sys.argv[1])
link, size = (stage / "descriptor-link").read_text().split()
raw = bytes.fromhex(link)
if len(raw) != 36 or raw[:4] != bytes.fromhex("01711220") or not 0 < int(size) <= 1048576:
    sys.exit("Invalid direct release descriptor link")
cid = "b" + base64.b32encode(raw).decode().rstrip("=").lower()
if (stage / "binding").read_bytes() != (cid + "\n").encode():
    sys.exit("Signed release descriptor binding disagrees with transport root")
print(cid)
PY
  ) || die "Invalid release descriptor binding"
  fetch_bounded "$(awk '{print $2}' "$WW_TMPDIR/descriptor-link")" block get "$descriptor_cid" > "$WW_TMPDIR/descriptor.cbor" \
    || die "Cannot fetch release descriptor block"
  [ "$(wc -c < "$WW_TMPDIR/descriptor.cbor")" -eq "$(awk '{print $2}' "$WW_TMPDIR/descriptor-link")" ] \
    || die "Release descriptor size mismatch"

  descriptor_hash=$(awk '{print substr($1, 9)}' "$WW_TMPDIR/descriptor-link")
  [ "$(file_sha256 "$WW_TMPDIR/descriptor.cbor")" = "$descriptor_hash" ] || die "Release descriptor CID mismatch"
  if [ "$RELEASE_CID" = "$BOOTSTRAP_CID" ]; then
    # The verified R1 descriptor names ww-release and the four supported Hosts.
    [ "$descriptor_cid" = bafyreiavqux4s2baztgqwnvyqeh6ytxccpns5drvjunzkm5u76wx6mxuam ] \
      || die "Unexpected R1 descriptor"
  fi
  # Decode only the block whose local CID matches the signed binding. Kubo's
  # temporary repository uses offline commands for every operation.
  IPFS_PATH="$WW_TMPDIR/inspect-repo" fetch_bounded 65536 --offline init --profile=test > /dev/null \
    || die "Cannot initialize offline descriptor repository"
  KUBO_INPUT="$WW_TMPDIR/descriptor.cbor" IPFS_PATH="$WW_TMPDIR/inspect-repo" \
    fetch_bounded 128 --offline block put --cid-codec=dag-cbor > "$WW_TMPDIR/local-cid" \
    || die "Cannot import release descriptor into offline repository"
  cmp -s "$WW_TMPDIR/binding" "$WW_TMPDIR/local-cid" || die "Offline release descriptor CID mismatch"
  IPFS_PATH="$WW_TMPDIR/inspect-repo" fetch_bounded 8388608 --offline dag get "$descriptor_cid" > "$WW_TMPDIR/descriptor.json" \
    || die "Cannot decode release descriptor"

  python3 -I - "$WW_TMPDIR" "$expected_channel" "$BIN_PATH" > "$WW_TMPDIR/artifact-budgets.json" <<'PY' || die "Invalid release descriptor channel or artifact sizes"
import base64
import json
from pathlib import Path
import re
import sys

stage = Path(sys.argv[1])
envelope, fields = json.loads((stage / "descriptor.json").read_text())
version = fields["schema"]
if (type(envelope) is not int or envelope != 1 or type(version) is not int
        or version not in (1, 2) or (sys.argv[2] and fields["channel"] != sys.argv[2])):
    sys.exit(1)
host_path = sys.argv[3]
deployment = fields["deployment"]
required = {"fhs/boot/kernel.wasm", "fhs/bin/status.wasm"}
if version == 1:
    files = [deployment["kernel"], deployment["status"]]
    if "welcome" in deployment:
        required.add("fhs/bin/welcome.wasm")
        files.append(deployment["welcome"])
    if "files" in deployment or {f["path"] for f in files} != required:
        sys.exit("Invalid legacy FHS deployment")
else:
    files = deployment["files"]
    if set(deployment) != {"root", "compatibility", "files"} or not isinstance(files, list) or not 2 <= len(files) <= 128:
        sys.exit("Invalid FHS inventory")
    paths = [f["path"] for f in files]
    if paths != sorted(paths) or not required.issubset(paths):
        sys.exit("Unsorted or incomplete FHS inventory")

checksums = {line[66:]: line[:64] for line in (stage / "CHECKSUMS.txt").read_text().splitlines()[1:]}
selected = {}
def select(artifact, ceiling):
    path = artifact["path"]
    size = artifact["size"]
    if path in selected or type(size) is not int or not 0 < size <= ceiling:
        sys.exit("Invalid authenticated artifact size for " + path)
    if path not in checksums:
        sys.exit("Missing or duplicate SHA-256 entry: " + path)
    if version == 2:
        digest = base64.b64encode(bytes.fromhex(checksums[path])).decode().rstrip("=")
        if artifact["sha256"] != {"/": {"bytes": digest}}:
            sys.exit("Checksum mismatch: " + path)
    selected[path] = {"root": artifact["root"]["/"], "size": size}

for artifact in files:
    path = artifact["path"]
    if (len(path) > 255 or not re.fullmatch(r"fhs(?:/[a-z0-9][a-z0-9_.-]*){1,60}", path)
            or any(part.endswith(".") for part in path.split("/"))
            or any(str(parent) in selected for parent in Path(path).parents)):
        sys.exit("Unsafe FHS path")
    select(artifact, 268435456)
if sum(item["size"] for item in selected.values()) > 1073741824:
    sys.exit("FHS exceeds byte limit")
if set(selected) != {p for p in checksums if p == "fhs" or p.startswith("fhs/")}:
    sys.exit("Unlisted FHS payload")
(stage / "fhs-paths").write_text("".join(path + "\n" for path in selected))
(stage / "descriptor-version").write_text(str(version))
for host in fields["hosts"]:
    if host["artifact"]["path"] == host_path:
        select(host["artifact"], 1073741824)
if host_path not in selected:
    sys.exit("Descriptor omits the requested Host")
json.dump(selected, sys.stdout)
PY
}

# The independently pinned verifier predates the no-progress deadline. Forward
# only its release reads to the operator's native endpoint. The verifier still
# authenticates each response independently of the shell's staging directory.
run_native() {
  python3 -I - "$BOOTSTRAP_IPFS_URL" "$RELEASE_CID" "$WW_TMPDIR" "$@" <<'PY_NATIVE' &
import base64
import http.client
import http.server
import json
import os
from pathlib import Path
import re
import secrets
import signal
import subprocess
import sys
import time
from urllib.parse import parse_qs, unquote, urlsplit

upstream, release, stage, *command = sys.argv[1:]
base = urlsplit(upstream)
if base.scheme not in ("http", "https") or not base.hostname or base.query or base.fragment:
    sys.exit("Invalid native Kubo HTTP endpoint")
prefix = "/" + secrets.token_hex(24)
budgets = Path(stage, "artifact-budgets.json")
sizes = {"/ipfs/" + item["root"]: item["size"] for item in
         json.loads(budgets.read_text()).values()} if budgets.exists() else {}
metadata = {f"/ipfs/{release}/{name}": limit for name, limit in
            (("CHECKSUMS.txt", 1048576), ("CHECKSUMS.txt.sig", 64), ("RELEASE-DESCRIPTOR", 128))}
total_seconds, idle_seconds = 300, 30

def expired(signum, frame):
    raise TimeoutError()

class KuboReply(http.client.HTTPResponse):
    # HTTPResponse normally discards chunked trailers. Kubo can report an error
    # here after sending a successful status and a prefix of the file.
    def _read_and_discard_trailer(self):
        trailers = http.client.parse_headers(self.fp)
        if any(trailers.get_all("X-Stream-Error", [])):
            raise ValueError("native Kubo response contains a stream error trailer")

class ReleaseReads(http.server.BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_POST(self):
        target = urlsplit(self.path)
        args = parse_qs(target.query)
        if set(args) != {"arg"} or len(args["arg"]) != 1:
            return self.send_error(400)
        arg = args["arg"][0]
        if target.path == prefix + "/api/v0/block/get" and re.fullmatch(r"b[a-z2-7]+", arg):
            limit = 2097152 if arg == release else 1048576
        elif target.path == prefix + "/api/v0/cat" and arg in metadata:
            limit = metadata[arg]
        elif target.path == prefix + "/api/v0/cat" and arg in sizes:
            limit = sizes[arg]
        elif not sizes and target.path == prefix + "/api/v0/cat" and re.fullmatch(
                r"/ipfs/(b[a-z2-7]+|Qm[1-9A-HJ-NP-Za-km-z]{44})", arg):
            # Legacy roots without shell size metadata still undergo native
            # artifact selection and verification.
            limit = 1073741824
        else:
            return self.send_error(404)
        end = time.monotonic() + total_seconds
        def arm():
            remaining = end - time.monotonic()
            if remaining <= 0:
                raise TimeoutError()
            signal.setitimer(signal.ITIMER_REAL, min(idle_seconds, remaining))

        conn_type = http.client.HTTPSConnection if base.scheme == "https" else http.client.HTTPConnection
        # Let SIGALRM enforce the deadline. A simultaneous socket timeout
        # can let SIGALRM interrupt the diagnostic in the exception handler.
        conn = conn_type(base.hostname, base.port, timeout=idle_seconds + 1)
        conn.response_class = KuboReply
        sent = False
        try:
            arm()
            headers = {}
            if base.username is not None:
                auth = unquote(base.username) + ":" + unquote(base.password or "")
                headers["Authorization"] = "Basic " + base64.b64encode(auth.encode()).decode()
            conn.request("POST", base.path.rstrip("/") + self.path[len(prefix):], headers=headers)
            response = conn.getresponse()
            if not 200 <= response.status < 300:
                return self.send_error(502, "Native Kubo request failed")
            if response.length is not None and response.length > limit:
                raise ValueError("native Kubo response exceeds byte limit")
            if response.getheader("X-Stream-Error"):
                raise ValueError("native Kubo response contains a stream error")
            self.send_response(200)
            self.send_header("Transfer-Encoding", "chunked")
            self.send_header("Connection", "close")
            self.end_headers()
            sent = True
            arm()
            while True:
                data = response.read1(min(65536, limit + 1))
                if not data:
                    if response.length:
                        raise ValueError("truncated native Kubo response")
                    break
                limit -= len(data)
                if limit < 0:
                    raise ValueError("native Kubo response exceeds byte limit")
                self.wfile.write(b"%x\r\n" % len(data) + data + b"\r\n")
                arm()
            self.wfile.write(b"0\r\n\r\n")
        except (OSError, ValueError, http.client.HTTPException) as error:
            if isinstance(error, TimeoutError):
                deadline = "total" if time.monotonic() >= end else "no-progress"
                error = f"native Kubo transfer exceeded {deadline} deadline"
            print(f"Native Kubo transfer failed: {error}", file=sys.stderr)
            # A missing final chunk makes a failure after headers visible to R1.
            if not sent:
                self.send_error(502, "Native Kubo transfer failed")
        finally:
            signal.setitimer(signal.ITIMER_REAL, 0)
            conn.close()

    protocol_version = "HTTP/1.1"

def stop(signum, frame):
    raise SystemExit(128 + signum)

for sig in (signal.SIGTERM, signal.SIGHUP, signal.SIGINT):
    signal.signal(sig, stop)
with http.server.HTTPServer(("127.0.0.1", 0), ReleaseReads) as server:
    child = os.fork()
    if child == 0:
        signal.signal(signal.SIGTERM, signal.SIG_DFL)
        signal.signal(signal.SIGALRM, expired)
        server.serve_forever()
        os._exit(0)
    try:
        local = f"http://127.0.0.1:{server.server_port}{prefix}"
        native = subprocess.Popen(command, env={**os.environ, "IPFS_API": local})
        try:
            sys.exit(native.wait())
        finally:
            if native.poll() is None:
                native.terminate()
                native.wait()
    finally:
        os.kill(child, signal.SIGTERM)
        os.waitpid(child, 0)
PY_NATIVE
  KUBO_WORKER_PID=$!
  native_status=0
  wait "$KUBO_WORKER_PID" || native_status=$?
  KUBO_WORKER_PID=""
  return "$native_status"
}

# Keep this post-install step independent of the signed installation result.
configure_path() {
  input=unattended
  if [ -t 0 ] || [ -p /dev/stdin ]; then input=interactive; fi
  python3 -I - "$input" "${PPID:-0}" <<'PYTHON'
import contextlib
import fcntl
import os
from pathlib import Path
import pwd
import re
import select
import shutil
import stat
import sys


def append_config(home, destination, command):
    """Append one command, keeping the existing inode, bytes and permissions."""
    if (not home.is_absolute() or home == home.parent or home not in destination.parents
            or ".." in destination.parts):
        raise ValueError("startup file must be inside an absolute home directory")

    uid = os.geteuid()
    directory_flags = os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW
    with contextlib.ExitStack() as handles:
        directory = os.open("/", directory_flags)
        handles.callback(os.close, directory)
        for depth, part in enumerate(destination.parent.parts[1:], start=1):
            try:
                child = os.open(part, directory_flags, dir_fd=directory)
            except FileNotFoundError:
                if depth < len(home.parts):
                    raise
                try:
                    os.mkdir(part, 0o700, dir_fd=directory)
                except FileExistsError:
                    pass  # A concurrent installer may have created it.
                child = os.open(part, directory_flags, dir_fd=directory)
            handles.callback(os.close, child)
            directory = child
            info = os.fstat(child)
            inside_home = depth >= len(home.parts) - 1
            # Root-owned sticky directories (e.g. /tmp) protect existing names.
            sticky_parent = not inside_home and info.st_uid == 0 and info.st_mode & stat.S_ISVTX
            if (info.st_uid not in ((uid,) if inside_home else (0, uid))
                    or (info.st_mode & 0o022 and not sticky_parent)):
                raise ValueError("unsafe startup directory ownership or permissions")

        if not os.fstat(directory).st_mode & stat.S_IWUSR:
            raise ValueError("startup directory is read-only")
        flags = os.O_RDWR | os.O_APPEND | os.O_NOFOLLOW | os.O_NONBLOCK
        name = destination.name
        try:
            info = os.stat(name, dir_fd=directory, follow_symlinks=False)
        except FileNotFoundError:
            fd = os.open(name, flags | os.O_CREAT | os.O_EXCL, 0o600, dir_fd=directory)
        else:
            if not stat.S_ISREG(info.st_mode):
                raise ValueError("startup file must be a regular file")
            fd = os.open(name, flags, dir_fd=directory)
        with os.fdopen(fd, "rb") as config:
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
            info = os.fstat(fd)
            if (not stat.S_ISREG(info.st_mode) or info.st_uid != uid or info.st_nlink != 1
                    or not info.st_mode & stat.S_IWUSR or info.st_mode & 0o7022):
                raise ValueError("unsafe startup file ownership, links or permissions")

            line = command.encode("ascii")
            newline = b"\n"
            terminated = True
            for existing in config:
                terminated = existing.endswith(b"\n")
                if terminated:
                    newline = b"\r\n" if existing.endswith(b"\r\n") else b"\n"
                if existing.rstrip(b"\r\n") == line:
                    return False
            addition = (b"" if terminated else newline) + line + newline
            # Append in one write. A short write can only add a prefix of our
            # command. Roll back that prefix if nobody else has appended since.
            written = os.write(fd, addition)
            if written != len(addition):
                if os.fstat(fd).st_size == info.st_size + written:
                    os.ftruncate(fd, info.st_size)
                raise OSError("incomplete startup file write")
            return True


def startup_file(shell_path, home):
    shell = shell_path.name
    if shell == "zsh":
        return Path(os.environ.get("ZDOTDIR", str(home))) / ".zshrc"
    if shell == "bash":
        if sys.platform != "darwin":
            return home / ".bashrc"
        for name in (".bash_profile", ".bash_login", ".profile"):
            if os.path.lexists(home / name):
                return home / name
        return home / ".bash_profile"
    if shell == "fish":
        base = os.environ.get("XDG_CONFIG_HOME") or home / ".config"
        return Path(base) / "fish/conf.d/ww-path.fish"
    if shell in ("ksh", "ksh93", "mksh"):
        path = Path(os.environ.get("ENV", ""))
        if (path.name in (".kshrc", "kshrc", ".mkshrc") and path.is_absolute()
                and re.fullmatch(r"[a-zA-Z0-9_./-]+", str(path)) and os.path.lexists(path)):
            return path
    if shell == "csh" and shell_path.is_absolute():
        # macOS hard-links csh to tcsh. Linux can select either implementation
        # through alternatives. Identify the binary without executing SHELL.
        for binary in ("/bin/tcsh", "/bin/bsd-csh", "/usr/bin/tcsh", "/usr/bin/bsd-csh"):
            try:
                if shell_path.samefile(binary):
                    shell = Path(binary).name
                    break
            except OSError:
                continue
    if shell in ("tcsh", "bsd-csh"):
        if shell == "tcsh" and os.path.lexists(home / ".tcshrc"):
            return home / ".tcshrc"
        return home / ".cshrc"
    return None


def foreground_pipeline(tty, caller):
    # A job-control shell gives its foreground pipeline a separate process group.
    group = os.getpgrp()
    return caller > 1 and os.tcgetpgrp(tty.fileno()) == group and os.getpgid(caller) != group


def matches_caller(shell_path):
    # SHELL selects the startup file. Identify the installer shell's parent
    # separately before suggesting that the user reload that file here.
    caller = int(sys.argv[2])
    shell = shell_path.name
    if (not shell_path.is_absolute() or sys.argv[1] != "interactive"
            or not all(os.isatty(fd) for fd in (1, 2)) or caller <= 1
            or shell in ("sh", "ash", "busybox")):
        return False
    try:
        with open("/dev/tty", "rb", buffering=0) as tty:
            if not foreground_pipeline(tty, caller) or os.getsid(caller) != os.getsid(0):
                return False
        if sys.platform == "darwin":
            import ctypes
            path = ctypes.create_string_buffer(4096)  # PROC_PIDPATHINFO_MAXSIZE
            proc_pidpath = ctypes.CDLL("/usr/lib/libproc.dylib").proc_pidpath
            if proc_pidpath(caller, path, len(path)) <= 0:
                return False
            executable = Path(os.fsdecode(path.value))
        elif sys.platform.startswith("linux"):
            executable = Path(f"/proc/{caller}/exe")
        else:
            return False
        # The configured path may itself be a misleadingly named symlink.
        names = {"csh": ("csh", "tcsh", "bsd-csh"), "ksh": ("ksh", "ksh93", "mksh")}
        return (executable.resolve(strict=True).name in names.get(shell, (shell,))
                and shell_path.samefile(executable))
    except (ImportError, AttributeError, OSError, RuntimeError):
        return False


def consent(destination):
    if (os.environ.get("WW_CONFIGURE_PATH") != "1"
            or sys.argv[1] != "interactive" or not all(os.isatty(fd) for fd in (1, 2))
            or os.environ.get("TERM", "dumb") == "dumb"
            or any(key in os.environ for key in ("CI", "NONINTERACTIVE", "WW_NONINTERACTIVE"))):
        return False
    try:
        with open("/dev/tty", "r+b", buffering=0) as tty:
            if not foreground_pipeline(tty, int(sys.argv[2])):
                return False
            tty.write(f"Startup file  {destination}\nAdd Wetware to your shell PATH? [y/N] ".encode())
            ready, _, _ = select.select([tty], [], [], 15)
            if not ready:
                tty.write(b"\n")
                return False
            answer = tty.read(256)
            if not answer:
                tty.write(b"\n")
            return answer.strip().lower() in (b"y", b"yes")
    except OSError:
        return False


def next_steps(available=False, leading_blank=True):
    ww = "ww" if available else "~/.ww/bin/ww"
    steps = [(ww + " boot", "Start Wetware"),
             (ww + " daemon install", "Install as a background service")]
    print("\nNext steps" if leading_blank else "Next steps")
    for cmd, description in steps:
        print(f"  {cmd:<27}  {description}")


def configure():
    home = Path(os.environ["HOME"])
    bin_dir = home / ".ww/bin"
    if ":" in str(bin_dir):
        print("The installation path contains a colon.")
        next_steps()
        return
    for entry in os.get_exec_path():
        try:
            present = bin_dir.samefile(entry or ".")
        except OSError:
            continue
        if present:
            resolved = shutil.which("ww")
            available = resolved is not None and os.path.samefile(resolved, bin_dir / "ww")
            if not available:
                print("Another ww takes precedence on PATH. Use the installed path below.")
            next_steps(available=available, leading_blank=not available)
            return

    shell_path = Path(os.environ.get("SHELL") or pwd.getpwuid(os.getuid()).pw_shell)
    shell = shell_path.name
    destination = startup_file(shell_path, home)
    if shell == "fish":
        command = 'contains -- "$HOME/.ww/bin" $PATH; or set -gx PATH "$HOME/.ww/bin" $PATH'
    elif shell in ("tcsh", "csh", "bsd-csh"):
        command = 'if ( ":${PATH}:" !~ *":${HOME}/.ww/bin:"* ) set path = ( "$HOME/.ww/bin" $path:q )'
    elif shell == "nu":
        command = "$env.PATH = ($env.PATH | prepend ($env.HOME | path join '.ww' 'bin'))"
    elif shell in ("sh", "ash", "dash", "busybox", "bash", "ksh", "ksh93", "mksh", "zsh"):
        command = 'case ":${PATH}:" in *":$HOME/.ww/bin:"*) ;; *) export PATH="$HOME/.ww/bin:$PATH" ;; esac'
    else:
        print("To use ww by name, add ~/.ww/bin to PATH in your shell configuration.")
        next_steps()
        return

    current_shell = matches_caller(shell_path)
    if destination and home.is_absolute() and home in destination.parents and ".." not in destination.parts:
        relative = str(destination.relative_to(home))
        name = "~/" + relative
        printable = name.isascii() and name.isprintable()
        if not printable:
            name = ascii(name)
        if consent(name):
            try:
                added = append_config(home, destination, command + " # Wetware PATH")
                if added:
                    print(f"✓ Added ~/.ww/bin to {name}")
                else:
                    print(f"~/.ww/bin is already configured in {name}")
                if printable:
                    # Keep tilde expansion and escape metacharacters in the literal suffix.
                    path = "~/" + re.sub(r"([^A-Za-z0-9_./-])", r"\\\1", relative)
                    reload_command = "." if shell in ("ksh", "ksh93", "mksh") else "source"
                    heading = "To use ww in this terminal:" if current_shell else f"In {shell}, run:"
                    print(f"\n{heading}\n  {reload_command} {path}")
                    print("\nOr open a new terminal.")
                    next_steps(available=current_shell)
                else:
                    print("Open a new terminal to use ww by name.")
                    next_steps()
                return
            except (ValueError, OSError) as error:
                print(f"Could not configure PATH: {ascii(str(error))}")
        else:
            print(f"For future sessions, you can add the command below to {name}.")
    elif shell == "nu":
        print("For future sessions, add the command below to the file named by $nu.config-path.")
    else:
        print("Startup files depend on your shell configuration. Choose your own startup file for persistence.")
    immediate = 'export PATH="$HOME/.ww/bin:$PATH"' if command.startswith("case ") else command
    heading = "For the current session, run:" if current_shell else f"In {shell}, run:"
    print(f"{heading}\n  {immediate}")
    next_steps()


configure()
PYTHON
}

if [ -n "$expected_channel" ] || [ -s "$WW_TMPDIR/descriptor-link" ] || [ "$RELEASE_CID" = "$BOOTSTRAP_CID" ]; then
  verify_descriptor
fi
status '>' 'Fetching Host...'
fetch_verified "$BIN_PATH" "${WW_TMPDIR}/ww" 1073741824
status '✓' 'Host verified'

if "$RECOVER"; then
  chmod +x "${WW_TMPDIR}/ww"
  run_native "${WW_TMPDIR}/ww" upgrade --recover-only --release "$RELEASE_CID" \
    --timeout-secs "$RECOVERY_TIMEOUT_SECS" \
    --trusted-release-keys "$TRUSTED_RELEASE_KEYS"
  exit 0
fi

if [ ! -f "$WW_TMPDIR/fhs-paths" ]; then
  # Legacy explicit-CID releases without descriptor links.
  printf '%s\n' fhs/boot/kernel.wasm fhs/bin/status.wasm > "$WW_TMPDIR/fhs-paths"
fi
while IFS= read -r payload; do
  mkdir -p "$WW_TMPDIR/${payload%/*}"
  fetch_verified "$payload" "$WW_TMPDIR/$payload" 268435456
done < "$WW_TMPDIR/fhs-paths"
status '✓' 'FHS verified'

# Independently reviewed verifier bytes. Only the exact R2 root selects
# the R2 Host, whose native installer validates the boot-v2 kernel contract.
verifier_root=$BOOTSTRAP_CID
if [ -f "$WW_TMPDIR/descriptor-version" ] && [ "$(cat "$WW_TMPDIR/descriptor-version")" = 2 ]; then
  [ -n "$INVENTORY_VERIFIER_CID" ] || die "No independent inventory verifier pinned"
  verifier_root=$INVENTORY_VERIFIER_CID
elif [ "$RELEASE_CID" = "$R2_VERIFIER_CID" ]; then
  verifier_root=$R2_VERIFIER_CID
fi
case "$verifier_root/$OS_NAME/$ARCH_NAME" in
  "$INVENTORY_VERIFIER_CID"/linux/aarch64) verifier_size=0; verifier_hash= ;;
  "$INVENTORY_VERIFIER_CID"/linux/x86_64) verifier_size=0; verifier_hash= ;;
  "$INVENTORY_VERIFIER_CID"/macos/aarch64) verifier_size=0; verifier_hash= ;;
  "$INVENTORY_VERIFIER_CID"/macos/x86_64) verifier_size=0; verifier_hash= ;;
  "$R2_VERIFIER_CID"/linux/aarch64) verifier_size=42120264; verifier_hash=b39d05dd5d8c3c53bea745fc00d4c01eba01da1d1c6c978797d26af2af2bb52e ;;
  "$R2_VERIFIER_CID"/linux/x86_64) verifier_size=41980128; verifier_hash=d8b379cfc9604a263c2d19df6869f0f8652684e585ca236e8cd08bd49ca304d9 ;;
  "$R2_VERIFIER_CID"/macos/aarch64) verifier_size=33748832; verifier_hash=848df3e2da4b68ed1835a5623e0f640306eb5be77a16abd2757afb2ae1a61c3b ;;
  "$R2_VERIFIER_CID"/macos/x86_64) verifier_size=37288312; verifier_hash=44c3b18ae98701841277840afa44a33ec6eee66f152bb118d4e0ea2952b7a46e ;;
  "$BOOTSTRAP_CID"/linux/aarch64) verifier_size=41957528; verifier_hash=b69bc0047fad1e69de8b3cf55f0c4b66cfbd6c54d7973a3e89b4db485227b927 ;;
  "$BOOTSTRAP_CID"/linux/x86_64) verifier_size=41652968; verifier_hash=edb12cd48e34cf13d60eeb9ac3b3789196a1f6d5e26a8b52a269a0952e42a9d8 ;;
  "$BOOTSTRAP_CID"/macos/aarch64) verifier_size=33857712; verifier_hash=1fd3a88757d8a1068c0ead50b4b2b535af580ad3c51375ea423d7d069e473e84 ;;
  "$BOOTSTRAP_CID"/macos/x86_64) verifier_size=36847256; verifier_hash=34d105775e63b9c6223414c8ee18b2f0ab1153ab51994ef37cbd6b2a13df4fb0 ;;
  *) die "No bootstrap verifier for this platform" ;;
esac
[ "$verifier_size" -gt 0 ] && [ "${#verifier_hash}" -eq 64 ] || die "Missing bootstrap verifier pin"
verifier=$WW_TMPDIR/ww
if [ "$RELEASE_CID" != "$verifier_root" ]; then
  verifier=$WW_TMPDIR/bootstrap-verifier
  fetch_bounded "$verifier_size" cat "/ipfs/$verifier_root/$BIN_PATH" --progress="$show_progress" > "$verifier" || die "Could not fetch bootstrap verifier"
fi
[ "$(wc -c < "$verifier")" -eq "$verifier_size" ] || die "Bootstrap verifier size mismatch"
[ "$(file_sha256 "$verifier")" = "$verifier_hash" ] || die "Bootstrap verifier checksum mismatch"
chmod +x "$verifier"
# The pinned verifier reports warnings separately from changed files and digests.
report=$WW_TMPDIR/install-report.json
run_native "$verifier" install --release "$RELEASE_CID" --trusted-release-keys "$TRUSTED_RELEASE_KEYS" \
  --json > "$report" || {
    result=$?
    cat "$report" >&2
    exit "$result"
  }
python3 -I - "$report" <<'PYTHON' >&2 || cat "$report" >&2
import json
import sys

with open(sys.argv[1], encoding="utf-8") as report:
    for warning in json.load(report)["warnings"]:
        # R1 includes the routine installation scope in its warnings array.
        if warning != "Host, baseline FHS, and identity only. Register a daemon separately with ww daemon install.":
            print(warning)
PYTHON
"${WW_HOME}/bin/ww" --version > /dev/null
printf '\n'
if "$show_progress"; then printf '✓ '; fi
printf 'Wetware installed successfully!\n\n  Location  ~/.ww\n  Release   %s\n\n' "$RELEASE_CID"
configure_path || printf '%s\n' 'Run ~/.ww/bin/ww directly or add ~/.ww/bin to PATH.'
}

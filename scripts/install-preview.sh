#!/bin/sh
# Local fresh-install candidate. Only the fixture builder supplies test pins.
{
set -eu
umask 077
export LC_ALL=C
die() {
  printf 'Error: %s\n' "$@" >&2
  exit 1
}
[ "$#" -eq 0 ] || die "This candidate only supports a fresh install."
case "$(uname -s)/$(uname -m)" in
  Darwin/arm64) platform=macos/aarch64 ;;
  Darwin/x86_64) platform=macos/x86_64 ;;
  Linux/aarch64) platform=linux/aarch64 ;;
  Linux/x86_64) platform=linux/x86_64 ;;
  *) die "No independent bootstrap verifier for this platform" ;;
esac
# These are installation media, independent of the selected release and Kubo.
channel='@CHANNEL@'
key='@KEY@'
verifier_root='@ROOT@'
case "$platform" in
  macos/aarch64) limit='@MAC_SIZE@'; expected='@MAC_SHA@' ;;
  macos/x86_64) limit='@MAC_X86_SIZE@'; expected='@MAC_X86_SHA@' ;;
  linux/aarch64) limit='@LINUX_SIZE@'; expected='@LINUX_SHA@' ;;
  linux/x86_64) limit='@LINUX_X86_SIZE@'; expected='@LINUX_X86_SHA@' ;;
esac
[ "${#expected}" = 64 ] && [ "$limit" -gt 0 ] || die "Missing bootstrap verifier pin"
OPENSSL=
if [ -n "${TMPDIR:-}" ]; then
  WW_TMPDIR=$(mktemp -d "$TMPDIR/ww.XXXXXXXXXX")
else
  WW_TMPDIR=$(mktemp -d)
fi
worker=
signal=KILL
starting=false
cancel() {
  signal=$1
  cancelled=$2
  # A trap can run between spawning the verifier and saving its PID.
  if ! "$starting"; then exit "$cancelled"; fi
}
cleanup() {
  trap '' INT TERM HUP
  if [ -n "$worker" ]; then
    kill -"$signal" "$worker" 2>/dev/null || :
    # Noninteractive shells can start asynchronous children with INT ignored.
    if [ "$signal" = INT ]; then kill -TERM "$worker" 2>/dev/null || :; fi
    wait "$worker" 2>/dev/null || :
  fi
  rm -rf "$WW_TMPDIR"
}
trap cleanup 0
trap 'cancel INT 130' INT
trap 'cancel TERM 143' TERM
trap 'cancel HUP 129' HUP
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
select_openssl
command -v ipfs >/dev/null 2>&1 || die "Kubo CLI (ipfs) not found." \
  "Install Kubo and rerun the installer."
command -v curl >/dev/null 2>&1 || die "curl not found." \
  "Install curl 8.4 or newer and rerun the installer."
# Before executing the verifier, cap unknown-length responses as they arrive.
# Older curl versions only apply --max-filesize to known lengths.
if ! curl -q --version 2>/dev/null |
  awk 'NR==1 { split($2,v,"."); ok=(v[1]>8 || (v[1]==8 && v[2]>=4)) } END { exit !ok }'
then
  die "curl 8.4 or newer is required to limit unknown-length transfers before execution." \
    "Update curl and rerun the installer."
fi
api=${IPFS_API:-http://localhost:5001}
case "$api" in
  http://*|https://*) ;;
  *) die "Expected an HTTP Kubo API." \
       "Set IPFS_API to an http:// or https:// endpoint and rerun the installer." ;;
esac
fetch() {
  url=$1
  bound=$2
  dest=$3
  curl -q --noproxy '*' --proto '=http,https' -gfsS --max-filesize "$bound" --max-time 300 \
    -X POST -D "$WW_TMPDIR/headers" -o "$dest" "$url" &
  worker=$!
  last=0
  ticks=0
  # A nonempty sample may have arrived just after the previous poll.
  # Count that interval so it cannot grant an extra second of idle time.
  while kill -0 "$worker" 2>/dev/null; do
    sleep 1
    bytes=0
    if [ -f "$dest" ]; then bytes=$(wc -c < "$dest"); fi
    if [ "$bytes" -gt "$last" ]; then ticks=1; last=$bytes; else ticks=$((ticks+1)); fi
    if [ "$ticks" -ge 30 ]; then
      kill -KILL "$worker" 2>/dev/null || :
      wait "$worker" 2>/dev/null || :
      worker=
      echo "Kubo transfer stalled" >&2
      return 1
    fi
  done
  status=0
  wait "$worker" || status=$?
  worker=
  [ "$status" = 0 ] || return 1
  awk '/^HTTP\// {ok=($2>=200 && $2<300)} tolower($0) ~ /^x-stream-error:/ {err=1} END{exit (!ok || err)}' "$WW_TMPDIR/headers"
}
if ! fetch "$api/api/v0/swarm/peers" 1048576 "$WW_TMPDIR/peers"; then
  repo=${IPFS_PATH:-"$HOME/.ipfs"}
  if [ ! -e "$repo/config" ] && [ ! -e "$repo/api" ]; then
    die "Kubo repository is not initialized. Check IPFS_PATH and IPFS_API." \
      "For a new local repository run: ipfs daemon --init" \
      "Wait for readiness, then rerun the installer."
  fi
  die "Kubo daemon is unavailable. Check IPFS_API." \
    "Start the Kubo daemon with: ipfs daemon" \
    "Wait for readiness, then rerun the installer."
fi
verifier="$WW_TMPDIR/verifier"
fetch "$api/api/v0/cat?arg=/ipfs/$verifier_root/bin/ww/$platform/ww" "$limit" "$verifier" ||
  die "Could not fetch bootstrap verifier"
[ "$(wc -c < "$verifier")" -eq "$limit" ] || die "Bootstrap verifier size mismatch"
actual=$("$OPENSSL" dgst -sha256 -r "$verifier") || die "Cannot compute bootstrap verifier digest"
[ "${actual%% *}" = "$expected" ] || die "Bootstrap verifier checksum mismatch"
keys=/etc/wetware/release-keys
if [ ! -e "$keys" ] && [ ! -L "$keys" ]; then
  if [ -e /etc/wetware ] || [ -L /etc/wetware ]; then
    [ -d /etc/wetware ] && [ -x /etc/wetware ] || die "Cannot inspect /etc/wetware"
  fi
  keys="$WW_TMPDIR/bootstrap-key"
  printf '%s\n' "$key" > "$keys"
fi
chmod 700 "$verifier"
# A foreground command defers shell traps. Wait on a tracked child instead.
# The verifier opens /dev/tty itself for the optional PATH prompt.
cancelled=0
starting=true
WW_INSTALL_CALLER=${PPID:-0} "$verifier" install --bootstrap-channel "$channel" --ipfs-url "$api" --trusted-release-keys "$keys" &
worker=$!
starting=false
[ "$cancelled" = 0 ] || exit "$cancelled"
status=0
wait "$worker" || status=$?
worker=
[ "$status" = 0 ] || exit "$status"
"$HOME/.ww/bin/ww" --version
echo "Wetware installed successfully!"
}

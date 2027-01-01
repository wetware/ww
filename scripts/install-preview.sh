#!/bin/sh
# Local fresh-install candidate. Only the fixture builder supplies test pins.
{
set -eu
umask 077
export LC_ALL=C
MIN_KUBO_VERSION=0.40.0
WW_KUBO_INSTALL=${WW_KUBO_INSTALL:-}
WW_KUBO_INIT=${WW_KUBO_INIT:-}
WW_KUBO_START=${WW_KUBO_START:-}
KUBO_CLI=
KUBO_INSTALL_KIND=
KUBO_INSTALL_DISPLAY=
KUBO_INSTALL_HELP=
KUBO_DAEMON_PID=
API_PROBE_STATUS=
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

version_at_least() {
  printf '%s\n%s\n' "$MIN_KUBO_VERSION" "$1" | awk '
    NR == 1 { min = $0 }
    NR == 2 { current = $0 }
    END {
      sub(/^v/, "", min)
      sub(/^v/, "", current)
      split(min, want, ".")
      split(current, have, ".")
      for (i = 1; i <= 3; i++) {
        want[i] += 0
        have[i] += 0
        if (have[i] > want[i]) exit 0
        if (have[i] < want[i]) exit 1
      }
      exit 0
    }'
}

prompt_eligible() {
  [ -r /dev/tty ] && [ -w /dev/tty ] && [ -t 1 ] && [ -t 2 ] || return 1
  case "${TERM:-dumb}" in ''|dumb) return 1 ;; esac
  [ -z "${CI:-}" ] && [ -z "${NONINTERACTIVE:-}" ] && [ -z "${WW_NONINTERACTIVE:-}" ] || return 1
  pgid=$(ps -o pgid= -p $$ 2>/dev/null) || return 1
  tpgid=$(ps -o tpgid= -p $$ 2>/dev/null) || return 1
  pgid=$(printf '%s' "$pgid" | tr -d ' ')
  tpgid=$(printf '%s' "$tpgid" | tr -d ' ')
  [ -n "$pgid" ] && [ -n "$tpgid" ] && [ "$pgid" = "$tpgid" ] && [ "$tpgid" != 0 ]
}

consent() {
  message=$1
  prompt_eligible || return 1
  printf '%s [y/N] ' "$message" > /dev/tty
  reply=
  cr=$(printf '\r')
  if IFS= read -r reply < /dev/tty; then
    case "$reply" in
      *"$cr") reply=${reply%"$cr"} ;;
    esac
    case "$reply" in
      y|Y|yes|YES|Yes) return 0 ;;
    esac
  fi
  return 1
}

authorize_action() {
  env_name=$1
  prompt_text=$2
  case "$env_name" in
    WW_KUBO_INSTALL) value=$WW_KUBO_INSTALL ;;
    WW_KUBO_INIT) value=$WW_KUBO_INIT ;;
    WW_KUBO_START) value=$WW_KUBO_START ;;
    *) die "Internal installer error: unknown authorization $env_name" ;;
  esac
  case "$value" in
    1|true|yes) return 0 ;;
    0|false|no) return 1 ;;
    '') ;;
    *) die "Invalid $env_name value." "Set $env_name=1 to authorize the action or $env_name=0 to decline it, then rerun the installer." ;;
  esac
  if consent "$prompt_text"; then
    return 0
  fi
  return 1
}

find_kubo_cli() {
  KUBO_CLI=
  if command -v ipfs >/dev/null 2>&1; then
    KUBO_CLI=$(command -v ipfs)
    return 0
  fi
  if command -v brew >/dev/null 2>&1; then
    prefix=$(brew --prefix kubo 2>/dev/null || true)
    if [ -n "$prefix" ] && [ -x "$prefix/bin/ipfs" ]; then
      KUBO_CLI="$prefix/bin/ipfs"
      return 0
    fi
  fi
  return 1
}

check_kubo_cli() {
  if ! version_output=$("$KUBO_CLI" version 2>/dev/null); then
    die "Kubo CLI at $KUBO_CLI could not report its version." \
      "Install Kubo $MIN_KUBO_VERSION or newer manually, then rerun the installer."
  fi
  version=$(printf '%s\n' "$version_output" | awk 'NR == 1 { print $3 }')
  if [ -z "$version" ] || ! version_at_least "$version"; then
    die "Incompatible Kubo CLI version ${version:-unknown} at $KUBO_CLI." \
      "Wetware requires Kubo $MIN_KUBO_VERSION or newer with 'ipfs name get' and 'ipfs name inspect --verify'." \
      "Upgrade Kubo manually (for example: brew upgrade kubo), then rerun the installer." \
      "No automatic upgrade was attempted."
  fi
  if ! commands_output=$("$KUBO_CLI" commands 2>/dev/null); then
    die "Kubo CLI at $KUBO_CLI could not list its commands." \
      "Install Kubo $MIN_KUBO_VERSION or newer manually, then rerun the installer."
  fi
  for required in "ipfs name get" "ipfs name inspect" "ipfs init" "ipfs daemon" "ipfs cat" "ipfs block get"; do
    if ! printf '%s\n' "$commands_output" | awk -v want="$required" '$0 == want { found = 1 } END { exit !found }'; then
      die "Kubo CLI at $KUBO_CLI is missing required command: $required." \
        "Install or upgrade Kubo to $MIN_KUBO_VERSION or newer manually, then rerun the installer."
    fi
  done
}

detect_kubo_installer() {
  KUBO_INSTALL_KIND=
  KUBO_INSTALL_DISPLAY=
  KUBO_INSTALL_HELP="Install Kubo $MIN_KUBO_VERSION or newer from https://docs.ipfs.tech/install/command-line/, or set IPFS_API to an existing Kubo API endpoint, then rerun the installer."
  os=$(uname -s 2>/dev/null || true)
  if [ "$os" = Darwin ]; then
    if command -v brew >/dev/null 2>&1; then
      KUBO_INSTALL_KIND=homebrew
      KUBO_INSTALL_DISPLAY="brew install kubo"
    else
      KUBO_INSTALL_HELP="Install Homebrew from https://brew.sh or install Kubo $MIN_KUBO_VERSION or newer from https://docs.ipfs.tech/install/command-line/, then rerun the installer."
    fi
  elif [ "$os" = Linux ]; then
    if command -v pacman >/dev/null 2>&1 && pacman -Si kubo >/dev/null 2>&1; then
      if [ "$(id -u 2>/dev/null || printf 1)" = 0 ]; then
        KUBO_INSTALL_KIND=pacman
        KUBO_INSTALL_DISPLAY="pacman -S --needed --noconfirm kubo"
      elif command -v sudo >/dev/null 2>&1; then
        KUBO_INSTALL_KIND=pacman
        KUBO_INSTALL_DISPLAY="sudo pacman -S --needed --noconfirm kubo"
      fi
    fi
  fi
}

run_kubo_installer() {
  case "$KUBO_INSTALL_KIND" in
    homebrew)
      HOMEBREW_NO_AUTO_UPDATE=1 HOMEBREW_NO_INSTALL_CLEANUP=1 brew install kubo
      ;;
    pacman)
      if [ "$(id -u 2>/dev/null || printf 1)" = 0 ]; then
        pacman -S --needed --noconfirm kubo
      else
        sudo pacman -S --needed --noconfirm kubo
      fi
      ;;
    *) return 1 ;;
  esac
}

ensure_kubo_cli() {
  if find_kubo_cli; then
    check_kubo_cli
    return 0
  fi
  detect_kubo_installer
  if [ -z "$KUBO_INSTALL_KIND" ]; then
    die "Kubo CLI (ipfs) not found." \
      "Install Kubo $MIN_KUBO_VERSION or newer manually, then initialize and start it." \
      "$KUBO_INSTALL_HELP" \
      "Alternatively set IPFS_API to an existing Kubo API endpoint and rerun the installer."
  fi
  if ! authorize_action WW_KUBO_INSTALL "Kubo CLI (ipfs) is not installed.
Install Kubo with: $KUBO_INSTALL_DISPLAY"; then
    die "Kubo CLI (ipfs) not found." \
      "Install Kubo $MIN_KUBO_VERSION or newer with: $KUBO_INSTALL_DISPLAY" \
      "Then initialize and start Kubo, or set IPFS_API to an existing Kubo API endpoint, and rerun the installer." \
      "$KUBO_INSTALL_HELP" \
      "For unattended package installation, set WW_KUBO_INSTALL=1."
  fi
  if ! run_kubo_installer; then
    die "Kubo package installation failed." \
      "Install Kubo $MIN_KUBO_VERSION or newer manually with: $KUBO_INSTALL_DISPLAY" \
      "Then rerun the installer."
  fi
  if ! find_kubo_cli; then
    die "Kubo installation completed but the ipfs CLI is still not available on PATH." \
      "Check the package installation output, add ipfs to PATH, and rerun the installer."
  fi
  check_kubo_cli
}

check_curl() {
  command -v curl >/dev/null 2>&1 || die "curl not found." \
    "Install curl 8.4 or newer and rerun the installer."
  if ! curl -q --version 2>/dev/null |
    awk 'NR==1 { split($2,v,"."); ok=(v[1]>8 || (v[1]==8 && v[2]>=4)) } END { exit !ok }'
  then
    die "curl 8.4 or newer is required to limit unknown-length transfers before execution." \
      "Update curl and rerun the installer."
  fi
}

set_api_from_multiaddr() {
  addr=$1
  case "$addr" in
    /ip4/127.0.0.1/tcp/*|/ip4/0.0.0.0/tcp/*)
      port=${addr##*/}
      case "$port" in
        ''|*[!0-9]*) return 1 ;;
        *) api="http://127.0.0.1:$port"; return 0 ;;
      esac
      ;;
    /ip6/::1/tcp/*|/ip6/\[::1\]/tcp/*)
      port=${addr##*/}
      case "$port" in
        ''|*[!0-9]*) return 1 ;;
        *) api="http://[::1]:$port"; return 0 ;;
      esac
      ;;
  esac
  return 1
}

resolve_local_api() {
  repo=$1
  if [ -f "$repo/api" ] && [ ! -L "$repo/api" ] && [ -r "$repo/api" ]; then
    addr=$(awk 'NR == 1 { gsub(/\r/, ""); print; exit }' "$repo/api" 2>/dev/null || true)
    if set_api_from_multiaddr "$addr"; then
      return 0
    fi
  fi
  if [ -f "$repo/config" ] && [ -n "${KUBO_CLI:-}" ]; then
    addr=$(IPFS_PATH="$repo" "$KUBO_CLI" config Addresses.API 2>/dev/null || true)
    if set_api_from_multiaddr "$addr"; then
      return 0
    fi
    return 1
  fi
  api=http://127.0.0.1:5001
}

api_post() {
  api_base=$1
  endpoint=$2
  dest=$3
  code=$(curl -q --noproxy '*' --proto '=http,https' -g -sS --max-filesize 1048576 --max-time 5 \
    -X POST -o "$dest" -w '%{http_code}' "$api_base/api/v0/$endpoint" 2>/dev/null) || code=000
  case "$code" in
    ''|*[!0-9]*) code=000 ;;
  esac
  printf '%s' "$code"
}

probe_kubo_api() {
  probe_base=$1
  code=$(api_post "$probe_base" id "$WW_TMPDIR/kubo-id")
  case "$code" in
    200)
      if awk '/"ID"/ { found = 1 } END { exit !found }' "$WW_TMPDIR/kubo-id" 2>/dev/null; then
        API_PROBE_STATUS=ready
        return 0
      fi
      API_PROBE_STATUS=invalid
      return 2
      ;;
    401|403)
      API_PROBE_STATUS=denied
      return 3
      ;;
    000)
      API_PROBE_STATUS=unreachable
      return 1
      ;;
    *)
      API_PROBE_STATUS="http_$code"
      return 2
      ;;
  esac
}

check_kubo_api_compatibility() {
  compat_base=$1
  code=$(api_post "$compat_base" version "$WW_TMPDIR/kubo-version")
  if [ "$code" != 200 ]; then
    die "Kubo API at $compat_base could not report its version (HTTP $code)." \
      "Use a compatible Kubo API and rerun the installer."
  fi
  version=$(awk -F'"Version":"' 'NF > 1 { split($2, part, "\""); print part[1]; exit }' "$WW_TMPDIR/kubo-version")
  if [ -z "$version" ] || ! version_at_least "$version"; then
    die "Incompatible Kubo API version ${version:-unknown} at $compat_base." \
      "Wetware requires Kubo $MIN_KUBO_VERSION or newer with 'ipfs name get' and 'ipfs name inspect --verify'." \
      "No automatic upgrade was attempted; upgrade Kubo and rerun the installer."
  fi
  code=$(api_post "$compat_base" commands "$WW_TMPDIR/kubo-commands")
  if [ "$code" != 200 ]; then
    die "Kubo API at $compat_base does not expose the required commands endpoint (HTTP $code)." \
      "Use a compatible Kubo API and rerun the installer."
  fi
  for needle in '"Name":"name"' '"Name":"get"' '"Name":"inspect"' '"Name":"block"' '"Name":"cat"'; do
    if ! awk -v needle="$needle" 'index($0, needle) { found = 1 } END { exit !found }' "$WW_TMPDIR/kubo-commands"; then
      die "Kubo API at $compat_base is missing required functionality ($needle)." \
        "Install or upgrade Kubo to $MIN_KUBO_VERSION or newer manually, then rerun the installer."
    fi
  done
}

start_kubo_daemon() {
  repo=$1
  if command -v nohup >/dev/null 2>&1; then
    IPFS_PATH="$repo" nohup "$KUBO_CLI" daemon --migrate=false </dev/null >/dev/null 2>&1 &
  else
    IPFS_PATH="$repo" "$KUBO_CLI" daemon --migrate=false </dev/null >/dev/null 2>&1 &
  fi
  KUBO_DAEMON_PID=$!
  attempts=0
  started=false
  while [ "$attempts" -lt 30 ]; do
    sleep 1
    if [ -f "$repo/api" ] && resolve_local_api "$repo" && probe_kubo_api "$api"; then
      started=true
      break
    fi
    if ! kill -0 "$KUBO_DAEMON_PID" 2>/dev/null; then
      break
    fi
    attempts=$((attempts + 1))
  done
  if [ "$started" != true ]; then
    kill "$KUBO_DAEMON_PID" 2>/dev/null || true
    wait "$KUBO_DAEMON_PID" 2>/dev/null || true
    KUBO_DAEMON_PID=
    die "Kubo daemon did not become ready." \
      "Check the repository at $repo and run: ipfs daemon" \
      "Then rerun the installer."
  fi
  printf 'Started Kubo daemon (PID %s) at %s.\n' "$KUBO_DAEMON_PID" "$api" >&2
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
KUBO_API_EXPLICIT=false
api=http://127.0.0.1:5001
if [ -n "${IPFS_API:-}" ]; then
  KUBO_API_EXPLICIT=true
  api=$IPFS_API
else
  ensure_kubo_cli
fi
check_curl
if [ "$KUBO_API_EXPLICIT" = true ]; then
  case "$api" in
    http://*|https://*) ;;
    *) die "Expected an HTTP Kubo API." \
         "Set IPFS_API to an http:// or https:// endpoint and rerun the installer." ;;
  esac
  while [ "${api%/}" != "$api" ] && [ "$api" != "http://" ] && [ "$api" != "https://" ]; do
    api=${api%/}
  done
  if probe_kubo_api "$api"; then
    check_kubo_api_compatibility "$api"
  else
    case "$API_PROBE_STATUS" in
      denied)
        die "Kubo API at $api denied access." \
          "Check IPFS_API and the Kubo API permissions, then rerun the installer."
        ;;
      unreachable)
        die "Configured Kubo API is unavailable at $api." \
          "Check IPFS_API and start or repair the Kubo daemon serving that endpoint, then rerun the installer." \
          "The installer did not change local Kubo state while IPFS_API is set."
        ;;
      *)
        die "Configured Kubo API at $api did not answer as a compatible Kubo daemon ($API_PROBE_STATUS)." \
          "Check IPFS_API and that the endpoint is a Kubo RPC API, then rerun the installer."
        ;;
    esac
  fi
else
  if [ -n "${IPFS_PATH:-}" ]; then
    repo=$IPFS_PATH
  else
    repo=$HOME/.ipfs
  fi
  local_ready=false
  if [ -f "$repo/config" ] || [ -f "$repo/api" ]; then
    if resolve_local_api "$repo"; then
      if probe_kubo_api "$api"; then
        local_ready=true
      fi
    else
      API_PROBE_STATUS=unreachable
    fi
  fi
  if [ "$local_ready" = true ]; then
    check_kubo_api_compatibility "$api"
  else
    case "$API_PROBE_STATUS" in
      denied)
        die "Kubo API at $api denied access." \
          "Check the Kubo API permissions or set IPFS_API to an authorized endpoint, then rerun the installer."
        ;;
      invalid|http_*)
        die "Kubo API at $api did not answer as a compatible Kubo daemon ($API_PROBE_STATUS)." \
          "Check IPFS_API, stop any conflicting service on that endpoint, and rerun the installer."
        ;;
      *)
        if [ ! -f "$repo/config" ]; then
          if ! authorize_action WW_KUBO_INIT "Kubo repository is not initialized at $repo.
Initialize it with: ipfs init"; then
            die "Kubo repository is not initialized. Check IPFS_PATH and IPFS_API." \
              "Initialize Kubo with: ipfs init (repository: $repo)" \
              "Or set IPFS_API to an existing Kubo API endpoint, then rerun the installer." \
              "For unattended initialization, set WW_KUBO_INIT=1."
          fi
          if ! IPFS_PATH="$repo" "$KUBO_CLI" init; then
            die "Kubo initialization failed." \
              "Inspect the error above, check IPFS_PATH, and rerun the installer."
          fi
        fi
        if ! authorize_action WW_KUBO_START "Kubo daemon is not running for repository $repo.
Start it with: ipfs daemon --migrate=false"; then
          die "Kubo daemon is unavailable. Check IPFS_API." \
            "Start the Kubo daemon for repository $repo with: ipfs daemon --migrate=false" \
            "Or set IPFS_API to an existing Kubo API endpoint, then rerun the installer." \
            "For unattended startup, set WW_KUBO_START=1."
        fi
        start_kubo_daemon "$repo"
        check_kubo_api_compatibility "$api"
        ;;
    esac
  fi
fi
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

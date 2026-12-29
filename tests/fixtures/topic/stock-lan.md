# Stock Host qualification on an OrbStack virtual LAN

This manual test extends the Docker evidence for
[#1043](https://github.com/wetware/ww/issues/1043).
[Recorded observations](stock-lan-evidence.txt) apply to one Mac.
Physical two-machine acceptance under
[#1050](https://github.com/wetware/ww/issues/1050) remains untested.

## Isolation and attribution

[The driver](../../stock_lan_linux.py) first verifies multicast in both
directions on an internal Docker bridge. It checks the source, destination,
ingress interface and TTL of three datagrams per direction. Each subsequent
scenario gets a new internal bridge. Before boot and after the scenario,
the driver checks both Host containers for a default IPv4 route or published
ports and requires three external TCP attempts per container to return
`ENETUNREACH`. These checks cover IPv4 routing and the tested destinations.
They do not assess IPv6, DNS forwarding or access to services on the bridge.

Each Linux `ww boot` uses the same immutable stock FHS root and a separate
home, Ed25519 identity and Kubo 0.33.0 repository. The driver runs key
generation with networking disabled. Each Host initially sees only its own
key. Each Kubo sidecar shares its Host's network namespace and runs
`ipfs daemon --offline` with mDNS disabled and empty bootstrap and peering
lists. The driver checks recursive pins for the FHS and local payload,
reads the payload through the loopback API and checks for swarm and mDNS
sockets. Kubo stores its repository on tmpfs. The driver removes its
containers, networks and working directories and checks for leftovers.

The [native probe](host/stock_lan_probe.rs) signs into the local Terminal
over loopback. The owner session provides `Stat`, `Announcer`, `Finder` and
`VatListener`. Each probe has a distinct libp2p transport identity.
An authorized call uses a separate probe stream and signs the Terminal
challenge with the caller's disposable Host key. The probe targets an
address from the provider record. The driver checks that address against
the Docker IP, listener and Host peer ID. The driver copies the opposite
key only for the subsequent cross-owner Terminal denial test.

## Scenarios

- In `dual`, `tcp` and `quic`, A announces its payload CID before B boots.
  Neither Host receives peer hints. Before probe B starts, the driver checks
  peer counts and interface traffic. B looks up A, then announces its CID
  for A to find. Both lookups occur after contact.
- Before service publication, the challenge protocol must be unavailable.
  The driver records and retries up to three concurrent-dial rejections
  before a stream opens. Only an unsupported-protocol response with zero
  challenge calls passes this control. Each owner then publishes a
  challenge service through
  `VatListener.serveAuthenticated`. The driver checks both authorized calls,
  denials, service counters and Host peer counts. Remote probe connections
  add one peer per Host beyond the local probe and remote Host.
- The driver takes B's `eth0` down and uses `ss -K` on both sides to tear
  down TCP connections. It checks B's multicast socket before, during and
  after the interruption. The TCP control requires a fresh SYN and restored
  peer counts. The QUIC control checks logical persistence by peer count.
  Both require restored multicast, provider records and successful calls
  in both directions. The dual case offers both listeners. A TCP target
  address does not establish which transport libp2p used for a stream.
- In `opt_out`, A uses `--discover off` and B uses `WW_DISCOVER=off`.
  The driver checks five seconds of packet counters, sockets and peer counts,
  then checks that B cannot find A's announced CID.

## Limits

The driver measures traffic during each phase. Background traffic can
contribute to the counters. A successful lookup after recovery can use a
cached record. The test does not fetch remote Kubo content, exercise online
Kubo networking, run a packaged application Cell or invoke the owner-session
`VatClient` dial path. It does not measure passive TCP timeout, prove QUIC
connection-ID continuity, or cover hardware, Wi-Fi, multihoming, NAT or load.

## Reproduce

Use the repository's WASI build prerequisites and OrbStack on macOS.
The commands expect the local Linux builder image used for
[activation](discovery-activation-evidence.txt) with Rust, Python 3 and
iproute2, the pinned Kubo image, and populated Cargo caches. Run from
the repository root in Bash. The fixture manifest keeps the manual probe
outside the main workspace build.

```bash
set -eo pipefail
export DOCKER_CONTEXT=orbstack
make fhs
cargo build --locked --bin ww
mkdir -p .context/tmp/{linux-ww-target,linux-stock-lan-probe-target}
build() {
 docker --context orbstack run --rm --pull=never --network none \
 -v "$PWD:/src:ro" -v "$HOME/.cargo/registry:/usr/local/cargo/registry:ro" \
 -v "$HOME/.cargo/git:/usr/local/cargo/git:ro" -v "$PWD/.context/tmp/$1:/target" \
 -w /src ww-linux-builder:local cargo "${@:2}"
}
build linux-ww-target build --locked --offline --bin ww
build linux-stock-lan-probe-target test --locked --offline \
  --manifest-path tests/fixtures/topic/host/Cargo.toml \
  --test stock_lan_probe --no-run --message-format=json > .context/tmp/probe-build.jsonl
probe=$(python3 - <<'PYTHON'
import json
from pathlib import Path
with open(".context/tmp/probe-build.jsonl") as stream:
    executable, = (Path(m["executable"]) for m in map(json.loads, stream)
                   if m.get("executable") and m["target"]["name"] == "stock_lan_probe")
print(Path(".context/tmp/linux-stock-lan-probe-target") / executable.relative_to("/target"))
PYTHON
)
python3 -u tests/stock_lan_linux.py \
  .context/tmp/linux-ww-target/debug/ww target/fhs "$probe" \
  --scenario all --output .context/stock-lan-orbstack-run.json 2>&1 |
  tee .context/stock-lan-orbstack-run.log
```

The separate activation and whiteout control also requires the local Kubo CLI.

```bash
python3 -u tests/discovery_activation_linux.py \
  .context/tmp/linux-ww-target/debug/ww target/fhs \
  --host-ww target/debug/ww \
  --output .context/tmp/activation-orbstack.json 2>&1 |
  tee .context/activation-orbstack.log
```

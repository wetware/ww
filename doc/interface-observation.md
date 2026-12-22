# Observing IPv4 interface generations

The opt-in [Host driver](../src/host/interfaces/watch.rs) feeds
[`InterfaceManager`](capabilities.md#interface-generations) on its LocalSet.
It owns observation for one epoch. The caller supplies the per-generation
owner future. No stock component starts the driver.

Subscribe before enumeration. Read notifications during enumeration and
drain the socket before accepting the result. A conflicting notification
invalidates a scan even when the final address is identical. Known link or
address discontinuities cancel affected owners immediately. An address
change can make another link's local address ambiguous.

A complete scan reconciles assignments. A periodic scan checks for drift
without replacing healthy generations. The provisional interval is five
seconds. Retry after 100 ms for a concurrent change, an interrupted dump or
an owner exit. An unusable snapshot or lost continuity retires uncertain
owners. A fatal observer error ends this run after joining owners. The
caller can start a new manager after cleanup. Keep driving `watch` after
cancelling its shutdown token until it returns.

The manager limits assignments and owners separately. The observer also
uses the assignment limit for link records. Read at most 64 datagrams per
batch before yielding. The driver queues no unbounded event history.
There is no maximum generation age. No observer can retract traffic already
sent between an OS change and its notification. Established connections
remain independent of discovery.

## Linux

The [Linux observer](../src/host/interfaces/watch/linux.rs) subscribes to
`RTMGRP_LINK` and `RTMGRP_IPV4_IFADDR` on a nonblocking `NETLINK_ROUTE`
socket. A second socket requests link and IPv4 address dumps. Each has
a 64 KiB user-space receive buffer. Discard interrupted dumps and rescan.
Treat `ENOBUFS`, truncation and invalid notification framing as continuity
loss. Require indexed, up, running multicast links. Exclude loopback,
point-to-point and tentative, deprecated or failed addresses. Use
`IFA_LOCAL` for the local address. Include ineligible assignments in the
duplicate check.

Fast CI runs the unprivileged Host tests. To exercise lifecycle mutations
on GNU/Linux, use Docker, Python 3 and jq. Build the binary for the image's
architecture and libc. Only the disposable container gets `NET_ADMIN`.
The observer runs as UID 65534 without capabilities. The driver creates
dummy links inside an isolated namespace and never edits Host links.

```bash
set -euo pipefail
binary=$(
  cargo test --locked -p ww --lib --no-run --message-format=json |
    jq -er 'select(.reason == "compiler-artifact" and .target.name == "ww" and .profile.test and .executable) | .executable'
)
image=$(docker build -q - <<'DOCKERFILE'
FROM debian:13-slim
RUN apt-get update && apt-get install -y --no-install-recommends iproute2
DOCKERFILE
)
python3 -u tests/interface_observer_linux.py "$binary" "$image"
```

The [driver](../tests/interface_observer_linux.py) inserts changes between
enumeration and commit, overflows a deliberately small receive buffer and
checks retirement of both owners. It then runs the live observer through
identical replacement, address replacement and index reuse. The unaffected
owner stays live. A duplicate local address blocks the ambiguous source
until removal. Cancellation joins all owners and restores the initial
descriptor count.

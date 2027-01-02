# Wetware

Peer-to-peer capability-secured OS for autonomous agents.
WASM processes ("cells") run with zero ambient authority — they
can only do what they've been explicitly granted.

Source: https://github.com/wetware/ww

## Quick reference

Ordinary startup requires no native-upgrade admission. Automatic native replacement
supports managed GNU ARM64 Linux/systemd and ARM64 macOS LaunchAgents with
loopback `/readyz`. Qualification and production activation remain separate gates. See [installation](../doc/installation.md).

```
ww boot                            # boot the installed FHS, independently of CWD
ww boot .                          # overlay the current directory on the selected root
ww boot --root-cid QmHash          # boot a complete immutable image
ww boot . --listen /ip4/0.0.0.0/tcp/2025  # libp2p swarm listener
ww boot . --http-listen 0.0.0.0:2080   # WAGI HTTP endpoint
ww boot . --http-dial api.example.com # allow outbound HTTP to host
ww boot . --with-http-admin 127.0.0.1:2026  # admin endpoint (default; use off to disable)
ww boot . --identity ~/.ww/identity    # Ed25519 key
ww boot . --stem 0xAddr --chain-id 1 --rpc-url https://rpc.example.com
                                  # on-chain epoch pipeline
```

## Core commands

| Command | What it does |
|---------|-------------|
| `ww init NAME` | Scaffold a new cell guest project |
| `ww build [PATH]` | Compile a native `wasm32-wasip3` component into `bin/` |
| `ww run SOURCE [ARG...]` | Run one command Cell using a provisioned image-bound Executor on a running Host |
| `ww pull [--host HOST] REF` | Verify a file by CID or UnixFS path locally or on an authenticated Host |
| `ww pull [--host HOST] --container REF` | Verify the Host-selected OCI branch and report the portable root CID and selected manifest CID (`native-pull`) |
| `ww boot [MOUNT...]` | Boot a node; mounts are `source[:target]` |
| `ww image check [MOUNT...]` | Check static PID0 compatibility without guest execution; imports content and retains Kubo pins |
| `ww push [PATH]` | Snapshot an FHS tree to IPFS; does not promote a deployment head |
| `ww keygen --output ~/.ww/identity` | Create a private Ed25519 identity file |
| `ww doctor` | Check dev environment (Rust, wasm target, Kubo) |
| `ww install --release CID` | Install signed Host, baseline FHS, and identity; no daemon or publication |
| `ww image upgrade --release CID` | Update the managed FHS without restarting the Host |
| `ww upgrade --release CID --timeout-secs N` | Authenticate, stage, stop, replace, restart, check readiness, and commit through `UpgradeCoordinator` |
| `ww uninstall` | Remove managed software and service registration; preserve user state |
| `ww daemon install/uninstall` | Register a disabled service, or stop/disable/remove owned registration |
| `ww ns add NAME --ipns KEY` | Add a namespace (IPFS mount layer) |
| `ww oci import` | Refuses until authenticated OCI distribution is integrated |

## Cell modes

Async RPC Cells use the capability-granted P3 transport. The Host sets no `WW_CELL_MODE` value. A caller can supply one in the guest environment.

| Listener | Guest inputs and outputs |
|----------|--------------------------|
| HTTP | CGI request metadata in the environment (including `REQUEST_METHOD`), request body on stdin, CGI response on stdout |
| Raw stream | Incoming stream bytes on stdin, outgoing stream bytes on stdout |
| Vat | RPC calls on an existing capability supplied at registration. A connection does not spawn a guest. |

## Architecture (three layers)

- **Host** (`ww` binary): libp2p swarm, selects `/boot/kernel.wasm` from each epoch's effective FHS, serves Membrane.
- **Kernel** (pid0): the packaged Rust kernel calls `membrane.graft()`, receives typed authority, and installs `/status`.
- **Children**: spawned with parent-selected narrow `Membrane` implementations.

## Capabilities after graft

peerId, Stat, grouped Network leaves, Routing fields, Runtime, Authority,
Identity, IPFS, and application-defined extras.

## Mounts

Every positional arg to `ww boot` is a mount: `source[:target]`.
Without `:target`, source mounts at `/` (image layer).
With `:target`, source overlays that guest path.
Select one image root with `--fhs-root` (or `WW_FHS_ROOT`), `--root-cid`,
`--stem`, or `--ipns-stem`. The installed image is the default. Explicit
namespace overlays apply before positional overlays. Directories merge recursively. `--kernel` and `WW_KERNEL`
are rejected; use a targeted `/boot/kernel.wasm` mount.

```
ww boot ./images/app ./config:/etc/myapp ~/data:/var/data
```

## Standard ports

| Port | Service |
|------|---------|
| 2025 | libp2p swarm |
| 2026 | Local HTTP admin (`/healthz`, metrics, peer ID, listen addrs); use `--with-http-admin off` to disable |
| 2080 | HTTP/WAGI |

## Develop → deploy

```sh
ww init myapp                 # scaffold
cd myapp && ww build          # compile to WASM
ww boot .                      # mount the image; selected PID0 controls execution
ww push . --ipfs-url http://localhost:5001   # publish to IPFS
ww boot /ipfs/<CID>            # mount the immutable image
```

## More info

- Architecture: `doc/architecture.md` in the repo
- Examples: `examples/` directory (echo, counter, oracle, chess)
- Full guide: [CLI reference](../doc/cli.md).
  Release DNSLink activation remains held.

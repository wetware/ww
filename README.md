# Wetware

[![CI](https://github.com/wetware/ww/actions/workflows/fast.yml/badge.svg)](https://github.com/wetware/ww/actions/workflows/fast.yml)

**Build AI swarms across machines you don't own.**

Wetware is a decentralized operating system for AI agents and their tools.
Each tool runs in a WebAssembly process called a **Cell**. You decide which
services it can use by giving it **capabilities** — references that let it
call specific operations, even when the service runs on another machine.

For example, you can give an agent a dictionary's lookup method while keeping
the ability to edit entries for yourself. The runtime enforces that limit
even if the agent passes the reference to another tool.

[Quickstart](doc/tutorials/first-host.md) · [Capabilities](doc/capabilities.md) · [Architecture](doc/architecture.md) · [Changelog](CHANGELOG.md)

## Install and boot Wetware

Follow the [v0.2.0 quickstart](doc/tutorials/first-host.md) to install a signed
release, start a Host, and query its bundled status Cell. With the Host running
on the default ports, try this in a second terminal.

```sh
curl -fsS http://127.0.0.1:2080/status
```

Look for `"status": "ok"` and a non-empty `peer_id` in the JSON response.
See [installation and recovery](doc/installation.md) for platform requirements
and trust configuration.

The rest of this README describes the development branch. The
[changelog](CHANGELOG.md#unreleased) tracks changes since the release.

## Features

- **Explicit delegation.** Each parent chooses the capabilities its child receives through a `Membrane`. Method restrictions follow a reference when a Cell passes it on.
- **Peer-to-peer calls.** Cells can share typed capabilities over libp2p. Service names locate a stream. A `Terminal` can authenticate callers and issue different capabilities to each identity.
- **Content-addressed code.** Pin a WebAssembly component by its content identifier (CID) to select the exact bytes you want to run.
- **WebAssembly components.** Build a Cell in a language that targets `wasm32-wasip3`. The [Oracle example](examples/oracle/) shows a typed service and its direct RPC tests. The default installation serves `/status` and does not include an Oracle route.

## Install an explicit release or build from source

To select an immutable release explicitly, supply its CID and a provisioned
public keyring:

```sh
sh scripts/install.sh --release "$RELEASE_CID" --trusted-release-keys /trusted/path/release-keys
```

For existing installations, `ww upgrade` supports authenticated IPNS selection
with an independently configured release identity and public keyring.
Installation does not register a daemon or configure name publication. Register
separately with `ww daemon install`, then start it through the native service manager.
Ordinary startup requires no native-upgrade admission. Automatic native replacement
supports managed GNU ARM64 Linux/systemd and ARM64 macOS LaunchAgents. Running
Hosts require a fixed loopback `/readyz` endpoint.
Qualification and production activation remain separate gates. See
[native platform limits](doc/native-upgrades.md).
`ww image upgrade` applies a signed FHS upgrade without replacing or restarting
the Host. Use `ww image upgrade --check` or `ww upgrade --check` for a dry run.
`ww uninstall` preserves user state. `UpgradeCoordinator` authenticates, stages,
replaces, and recovers native software under the installation mutation lock.
See [installation and recovery](doc/installation.md) for ownership, migration,
service activation, and outstanding upgrade integration gates.

To build just the native `ww` executable at `target/release/ww`:

```bash
make host
```

To build the Host, baseline FHS, and examples, first set up the
[WASI P3 toolchain](doc/cli.md#native-wasi-p3-toolchain):

```bash
make
```

Use `make fhs` to build and stage only the baseline FHS. With `ww` installed,
`ww doctor` reports missing WASI SDK, `component-ld`, or `wasm-tools` dependencies. `ww boot`
requires [Kubo](https://docs.ipfs.tech/install/) for both installed and local images. Kubo provides the image/content backend; Composer merges image
directories in-process, and provider routing uses Wetware's own swarm. Guest
compilation and pure/unit tests do not require a running Kubo daemon. See
[deployment startup requirements](doc/deployment.md).

Repository builds use committed Cargo lockfiles. See the
[lockfile policy and dependency-update workflow](doc/dependencies/lockfiles.md).

Commit source and small intentional fixtures, not compiled release artifacts.
`python3 scripts/check_repository_artifacts.py` checks committed Git bytes for
native binary headers, blobs over 1 MiB, and the retired historical fixture path.
Small archives are not inspected internally. Store build outputs outside Git.

### Run a node

```bash
ww boot                    # boot the installed FHS
ww image check            # validate static PID0 compatibility
ww boot .                  # explicitly overlay the current directory
```

### Build the example cells

```bash
make examples
```

The Rust example crates provide buildable guest components. Stock PID0 installs
`/status` by default. Operators can also authorize one recipient to launch a
command Cell from the effective FHS. See the [`ww run` provisioning instructions](doc/cli.md#ww-run).

## How it works

Mounts use `source[:/guest/target]`, for example `ww boot ./config:/etc/myapp`.
Local sources freeze once at startup; Stem updates reuse those exact snapshots.
Use explicit local paths (`./app`, `/path`, or `~/app`). Bare `ww boot` does not
mount CWD. It uses the installed FHS at `~/.ww/fhs`; `--fhs-root` selects another
baseline directory.

`ww boot` starts a libp2p node on port 2025 and merges any [image layers](doc/images.md)
into a virtual FHS filesystem. Precedence, from lowest to highest, is installed
baseline, authoritative Stem head, frozen namespace images, then frozen CLI
operations. The Host selects PID0 from `/boot/kernel.wasm` in that exact effective
root for every epoch. Invalid selected kernels fail without an alternate-kernel
fallback.
`ww build` places the application component at
`bin/<project-directory>.wasm`. `ww push` imports that image tree and reports its
IPFS directory-root CID. The Host does not use the application component as PID0
input. See the [image lifecycle](doc/images.md#build-and-publication).

Cells have no ambient node-control authority. Each Cell receives a fixed set
of WASI facilities including stdio, arguments and environment, clocks,
randomness, an image-root filesystem and private writable `/tmp`. Known-CID
reads depend on the execution context's root or cache wiring. See the
[WASI host functions](doc/api/wasm-guest.md#wasi-host-functions).

Node-control operations require explicitly granted, typed Cap'n Proto
capabilities. A method allowlist travels with the reference across local and
libp2p RPC boundaries and recursively confines capabilities returned through
it. Applications handle argument and resource filtering.

PID0 and ordinary children both receive a `Membrane`. PID0 receives a broad
root implementation. Each child receives the exact narrow implementation that
its parent passes to `Executor.spawn()`. Repeated `graft()` calls cannot add
authority because each server returns only its held references. After an epoch
transition, delegated host capabilities stay stale until an authorized ancestor
explicitly re-delegates fresh references or respawns the child.

[doc/architecture.md](doc/architecture.md) is the canonical reference; [doc/capabilities.md](doc/capabilities.md) is the capability surface.

### Cell modes

WASM processes ("cells") have no ambient node-control authority and receive
the WASI substrate described above. Async RPC Cells use the granted P3
transport. The Host sets no `WW_CELL_MODE` value. A caller can supply one in the guest environment.

| Listener | Guest inputs and outputs |
|----------|--------------------------|
| HTTP | CGI request metadata in the environment (including `REQUEST_METHOD`), request body on stdin, CGI response on stdout |
| Raw stream | Incoming stream bytes on stdin, outgoing stream bytes on stdout |
| Vat | RPC calls on an existing capability supplied at registration. A connection does not spawn a guest. |

## Standard ports

| Port | Service |
|------|---------|
| 2025 | libp2p swarm |
| 2026 | Local HTTP admin (`/healthz`, metrics, peer ID, listen addrs); disable with `--with-http-admin off` |
| 2080 | HTTP/WAGI |

## Publishing a cell

```sh
cd examples                                 # from the repository root
ww init myapp                                # scaffold a new cell project
cd myapp && ww build                         # compile to WASM
ww push . --ipfs-url http://localhost:5001   # publish to IPFS
```

The Rust PID0 does not automatically compose arbitrary guest components from
an image. A published guest requires an application-specific composition path.

## Learn more

- [Architecture map](https://wetware.github.io/ww/): interactive map of the current host, authority, cell, and network paths; see the [maintenance guide](diagrams/README.md) for updates
- [Positioning](doc/positioning.md): the JTBD-anchored category claim and audience
- [Architecture](doc/architecture.md): design principles and capability flow
- [Capabilities](doc/capabilities.md): the capability model and Cap'n Proto schemas
- [CLI reference](doc/cli.md): full command-line usage
- [Release rehearsal](doc/release-rehearsal.md): disposable genuine-artifact and consumer qualification
- [Image layout](doc/images.md): FHS convention, mounts, on-chain coordination
- [Provider routing](doc/routing.md): independent discovery and host-PeerID announcement capabilities
- [Keys & identity](doc/keys.md): Ed25519 identity management
- [RPC transport](doc/rpc-transport.md): transport plumbing and scheduling model
- [Glia language specification](doc/glia/README.md) and conformance corpus for the planned ML frontend
- [Guest runtime](doc/guest-runtime.md): async runtime for WASM guests
- [Runtime topology](doc/runtimes.md): host service threads and filesystem lifecycle
- [Local observability](doc/observability.md): reproduce a Cell incident and follow metrics, logs, and traces in Grafana
- [Replay protection](doc/replay-protection.md): epoch-bound authentication
- [Examples](examples/): echo, counter, oracle, chess, discovery, and snap-hello-rs

## Origins

Wetware began in 2020 as an experiment in programming a cluster of computers
from an interactive shell. The [original Go implementation](https://github.com/wetware/pkg)
and [CASM](https://github.com/wetware/casm), the project's peer discovery and
cluster membership toolkit, preserve that early work. Development continues
here in Rust.

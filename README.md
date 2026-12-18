# Wetware

[![CI](https://github.com/wetware/ww/actions/workflows/fast.yml/badge.svg)](https://github.com/wetware/ww/actions/workflows/fast.yml)
[![Version](https://img.shields.io/github/v/tag/wetware/ww?filter=v%2A&sort=semver&label=version&color=6750A4)](https://github.com/wetware/ww/tags)
[![Documentation](https://img.shields.io/badge/docs-wetware.run-287C70)](https://docs.wetware.run/)
[![Last commit](https://img.shields.io/github/last-commit/wetware/ww/master?color=287C70)](https://github.com/wetware/ww/commits/master/)

[![WASI Preview 3](https://img.shields.io/badge/WASI-Preview%203-654FF0?logo=webassembly&logoColor=white)](doc/cli.md#native-wasi-p3-toolchain)
[![libp2p](https://img.shields.io/badge/libp2p-5A67D8)](https://libp2p.io/)
[![IPFS](https://img.shields.io/badge/IPFS-317C80?logo=ipfs&logoColor=white)](https://ipfs.tech/)
[![Cap'n Proto RPC](https://img.shields.io/badge/Cap%27n_Proto-RPC-B45309)](https://capnproto.org/rpc.html)

**Build AI swarms across machines you don't own.**

[Get started](doc/tutorials/first-host.md) · [Documentation](https://docs.wetware.run/) · [Architecture map](https://wetware.github.io/ww/) · [Changelog](CHANGELOG.md)

Wetware is a peer-to-peer operating system for AI agents and their tools.
It runs programs in WebAssembly processes called **Cells**. A Cell can call
a service on another machine using the same interface it uses locally.

Suppose two agents share a dictionary. One curates the entries. The other
looks up words using a tool it just generated. You can give that tool a
reference to the dictionary with only `lookup` enabled. Even if the tool
passes the reference to another Cell, the recipient still can't edit entries
through it.

That reference is a **capability**. It tells a program which service to call
and gives it permission to perform specific operations.

## Run your first Cell

**Using v0.2.0?** [Install Wetware and boot a Host](doc/tutorials/first-host.md),
then [run the welcome Cell from a local file](doc/tutorials/run-command.md#get-the-demo-cell).
That walkthrough covers ARM64 macOS, including the build and permission setup.

**Using a fresh preview installation?** With [Kubo](https://docs.ipfs.tech/install/)
running and `ww` on your path, start a Host in one terminal.

```sh
ww boot
```

Wait for `[kernel][INFO] ready`. In a second terminal, run the bundled Cell.

```console
$ ww run welcome

⚗️  Welcome to Wetware
────────────────────────────────────────────────────────────────────
Host Peer ID  12D3KooWMmoxZCyedxjHwQUDUM5Wfh4LHSjTqqjyamoLDwsm9D1c
Cell          welcome
Component     WASM · WASI Preview 3

✓  Your first command Cell ran successfully.
```

The [welcome Cell](examples/welcome/src/lib.rs) reads the identity of the
Host it runs on, so you’ll see your own Peer ID. Here’s the Rust code that
fetches it.

```rust
let response = membrane.graft_request().send().promise.await?;
let peer = response.get()?.get_peer_id()?;
```

The `Membrane` gives the Cell its initial capabilities and information
about its environment. On a [fresh preview install](doc/tutorials/run-command.md#run-the-bundled-welcome-cell)
with no saved Host, your caller gets a grant for this one command. To run your own code, the Host
operator must [authorize the caller and the program](doc/cli.md#ww-run).

## How it works

- **Choose the code.** A content identifier (CID) names the exact bytes
  of a WebAssembly component. You can [run the same Cell by file path or CID](doc/tutorials/run-command.md#optional--run-by-cid-and-ipns-name).
- **Choose the machine.** Each Host runs a libp2p node. A [Peer ID](doc/keys.md)
  identifies the node even when its network address changes.
- **Choose what to share.** Cells communicate through typed Cap'n Proto
  calls. The runtime enforces method restrictions across local and remote
  calls. Applications decide which arguments and resources to allow.

Read about [capabilities](doc/capabilities.md), the [guest environment](doc/api/wasm-guest.md)
and the [runtime architecture](doc/architecture.md).

## Build from source

From the repository root, `make host` builds the native executable at
`target/release/ww`. For the full system, set up the
[WASI Preview 3 toolchain](doc/cli.md#native-wasi-p3-toolchain), then run
`make` to build the Host, system image and [examples](examples/).

To start a Rust Cell project, put the built `ww` on your path and run
these commands from the repository root. The scaffold uses relative paths
to the system libraries.

```sh
cd examples
ww init myapp
cd myapp
ww build
```

The result is `bin/myapp.wasm`. See the [CLI reference](doc/cli.md) for
build and execution options and the [image guide](doc/images.md) for publication.

<details>
<summary>Listener inputs and default ports</summary>

### Cell modes

| Listener | What the Cell receives |
| --- | --- |
| HTTP | CGI request metadata in the environment and the body on stdin. Write the CGI response to stdout. |
| Raw stream | Incoming bytes on stdin. Write outgoing bytes to stdout. |
| Vat | RPC calls on a capability supplied at registration. A connection does not spawn a guest. |

The Host passes through `WW_CELL_MODE` if the caller sets it.

### Standard ports

| Port | Service |
| --- | --- |
| 2025 | libp2p swarm |
| 2026 | Local HTTP administration |
| 2080 | HTTP/WAGI |

</details>

## Development

Follow [distributed execution](https://github.com/wetware/ww/issues/1057)
and [Glia](doc/glia/README.md), a functional language for Wetware.
The [unreleased changelog](CHANGELOG.md#unreleased) tracks changes on `master`.

Contributions are welcome. [Browse open issues](https://github.com/wetware/ww/issues)
or [report a problem](https://github.com/wetware/ww/issues/new). Please
include the `ww` version, platform and steps to reproduce it.

## Origins

Wetware began in 2020 with an experiment in programming a cluster of
computers from an interactive shell. [Read the project history](https://github.com/wetware/.github/blob/master/HISTORY.md).

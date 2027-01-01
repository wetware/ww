# CLI Reference

## ww init

Scaffold a new typed cell guest project.

```
ww init <NAME>
```

Creates a Rust project with a Cap'n Proto schema, build script, and guest source.
The scaffold uses repository-relative dependencies: create the project under
`examples/` so `../../std/system` and `../../capnp` resolve.

## ww build

Compile a guest project to WASM.

```
ww build [PATH]
```

Targets native `wasm32-wasip3`, validates the component and its imports, then
places the artifact at `bin/<project-directory>.wasm`. Defaults to the current
directory. The resolved directory name determines the output filename; `ww build
app`, `ww build /path/to/app`, and `ww build` inside `app` all write `bin/app.wasm`.
The Cargo invocation must report exactly one WASM artifact for the project.

`ww build` rejects WASI 0.2 and socket imports. The command uses the pinned P3
toolchain described below.

The project directory is the image tree. Build does not create an image manifest
or calculate an image-root CID. Existing supporting files stay in place. See
[build and publication](images.md#build-and-publication) for the import rules.

### Native WASI P3 toolchain

Install Rust nightly `nightly-2026-08-30` with `rust-src`:

```sh
rustup toolchain install nightly-2026-08-30 \
  --profile minimal \
  --component rust-src
```

Download and extract WASI SDK 34.0. Download `wasm-tools` 1.258.0. Then set:

```sh
export WASI_SDK_PATH=/path/to/wasi-sdk-34.0-<arch>-<os>
export WASM_TOOLS=/path/to/wasm-tools
```

`WASM_TOOLS` is optional when the pinned executable is on `PATH`. Do not run
`rustup target add wasm32-wasip3`. The build compiles the Tier 3 standard
library from `rust-src`.

## Host selection and profiles

`ww auth check`, `ww stat`, `ww run`, `ww glia compile`, and `ww glia shell` select the same
authenticated Host. Without `--host`, the CLI preserves the personal Host
behavior: it derives the expected Host PeerID from `~/.ww/identity`, uses that
key for login, and connects to `127.0.0.1` on `--port` (`2025` by default).
`--host` and `--port` cannot be used together.

`--host` accepts one of three forms:

- A profile name under `~/.ww/hosts/<name>`.
- A libp2p PeerID whose addresses are resolved through the configured Kubo
  `POST /api/v0/routing/findpeer` API.
- A multiaddr with a terminal `/p2p/<peer-id>`, used directly without Kubo.

A profile is a simple `key=value` file. `peer_id` is required once; `address`
may repeat and supplies explicit multiaddrs; `credential` optionally names a
mode-restricted Ed25519 key file created with `ww keygen`. Without `credential`,
the default login credential remains `~/.ww/identity`. The profile PeerID is
the trusted Host pin; existing credential validation applies to the selected
key. The Host identity and login credential are independent.

```text
# ~/.ww/hosts/office
peer_id=12D3KooW...
address=/ip4/203.0.113.10/tcp/2025
address=/ip4/203.0.113.10/udp/2025/quic-v1
credential=~/.ww/credentials/office
```

Explicit addresses are used exclusively when present. An address-less profile
or bare PeerID resolves through Kubo at `--ipfs-url` or `IPFS_API` (default
`http://localhost:5001`), using the same 30-second budget as dialing. Multiple
addresses pass to stock libp2p dialing. Kubo addresses are untrusted routing
hints: the CLI verifies the expected Host PeerID before presenting the signer.
There is no fallback to localhost, another credential, or another routing
mechanism after a failure.

Named profiles require Unix ownership and permission checks. The CLI rejects
symlinks at `$HOME`, `.ww`, `hosts`, and the profile file. The current user must
own `~/.ww`, `~/.ww/hosts`, and the regular, single-link profile file. None
of these three paths may allow group or other writes. Use up to 64 ASCII
letters, digits, hyphens, underscores or dots for the name. A leading dot
and consecutive dots are invalid. Use an absolute credential path or a
relative path after `~/`.

An explicit multiaddr must end in `/p2p/<peer-id>`. A profile address can
omit the destination PeerID or specify the same PeerID as `peer_id`. The CLI
ignores malformed or mismatched Kubo hints. The native client uses TCP and
QUIC. A relay hop in a multiaddr does not enable circuit relay transport.
Isolated LAN and routing cluster tests do not establish WAN or NAT reachability.

### Glia source and Host trust

```sh
ww glia compile --host office hello.glia -o hello.wasm
ww run --host office hello.glia
ww glia shell --host office
```

The client reads `hello.glia` locally and sends its contents to the selected
Host. The shell sends submitted phrases to that Host. Choose a Host you trust
with the source and the result. The Host supplies the compiler and resolves
the standard library from its effective FHS. Checking the Host PeerID does
not verify the compiler or library contents.

`glia compile` returns the component to the client. The client writes
`hello.wasm` locally. For a local Glia source, `ww run` uses one authenticated
session to compile and run the result on the selected Host. The Host policy
authorizes compilation and execution separately. A compilation grant alone
does not permit execution.

## ww auth check

Authenticate to the selected [user Terminal](capabilities.md#user-terminal-login).
The command calls `Membrane.graft` and checks that the returned `peerId`
matches the pinned Host. Success prints the authenticated Host PeerID.

```sh
ww auth check
ww auth check --port 3025
ww auth check --host office
ww auth check --host 12D3KooW...
ww auth check --host /ip4/127.0.0.1/tcp/2025/p2p/12D3KooW...
```

Both `ww auth check` and `ww stat` connect to `127.0.0.1` on TCP port
`2025` by default when `--host` is absent. Use `--port` for another local
libp2p TCP listener. Changing the port leaves the expected Host PeerID
unchanged. With `--host`, the trusted Host pin and login credential follow
the Host-selection rules above. Each invocation creates a fresh transport
identity, verifies the Host before presenting a signer and closes the session
on exit. Ctrl-C cancels a pending RPC and closes the session without retrying.
The commands do not consult command search configuration and require no HTTP admin endpoint.

The effective FHS must select a policy at `/boot/auth.wasm`. Signed R3
installations bundle the [personal owner policy](capabilities.md#personal-owner-policy)
there, so a fresh personal installation works with `~/.ww/identity` without
manual enrollment or grants. An absent policy leaves the user Terminal
disabled. For development, `make owner-policy` builds `target/owner-policy.wasm`;
it can be mounted over a development root or installed FHS.

```sh
make owner-policy
ww boot ./target/owner-policy.wasm:/boot/auth.wasm --listen /ip4/127.0.0.1/tcp/2025
```

Run the client commands in a second terminal. Keep `~/.ww/identity` outside
all mounts. If the Host identity differs, check the selected port and
the identity used at boot. If the Host denies login, check the active
policy's credential mapping. A stale epoch requires a new invocation.

## ww stat

```sh
ww stat
ww stat --port 3025
ww stat --host office
```

After the same login and graft checks, `ww stat` calls `Stat.snapshot` once.
It prints the verified Host PeerID, connected peer count and listening
multiaddrs. The count can include the current CLI connection.

A policy can admit a user without granting `Stat`. In that case
`ww auth check` succeeds and `ww stat` exits with an error. Ask the Host
operator to grant `Stat` with permission to call `snapshot`. Neither command
grants execution authority.

## ww run

```sh
ww run SOURCE [ARG...]
```

On Unix, run one WASI P3 command Cell on an already-running Host.

Use a CLI and Host from the [same execution generation](capabilities.md#execution-generation).
The client requires `/ww/0.3.0/terminal`. Rebuild the FHS and policy with
the Host. There is no protocol fallback.

On Linux and macOS, clients built with `native-cells` can select an
[authorized prepared image](native-cells.md). Use the exact lowercase
SHA-256 digest of the selected `linux/arm64` manifest. For example, with
the prepared Alpine grant and its fixed command, run

```sh
ww run --container docker.io/library/alpine@sha256:e233f2058b0628266762f745a2c17e623b418e0090f47d223909d1f9a7d4367e
```

The CLI verifies the manifest CID. Repository text grants no authority.
This acquisition-only slice accepts only pinned manifests and never pulls,
follows a tag or retries a denial through Wasm. Transparent missing-content
acquisition through `ContainerStore` is a separate execution-integration
change and must not retry after authorization denial.
After SOURCE, `--container` is an ordinary argument to the Cell.
Host registration withholds container execution unless the operator selects
a [native profile](native-cells.md#run-one-prepared-profile) and the policy grants access.

All ordinary `ww run` operands authenticate to the selected Host's
[user Terminal](capabilities.md#user-terminal-login). Without `--host` the
CLI uses `~/.ww/identity` and the local `--port`; with `--host` it follows the
Host-selection and profile rules above. The session supplies policy-issued
execution authority. `Runtime` and a unique image-bound `command.executor`
extra are mutually exclusive; duplicate, empty or ambiguous designations are
refused.

`--host` and `--port` select the Host and cannot be combined. `--ipfs-url`
(or `IPFS_API`) configures Kubo for PeerID resolution and for explicit
IPNS/UnixFS resolution when the session lacks general `Runtime`. Arguments
after SOURCE belong to the Cell, including `--host`, `--port` and
`--ipfs-url`.

A bare command name such as `welcome` searches `WW_PATH`. When `WW_PATH` is
unset it implicitly equals `@host`. A set-but-empty `WW_PATH` disables named
lookup. Otherwise `WW_PATH` is a colon-separated list searched exactly in
order. `@host` expands in place to the authenticated session's policy-selected
`commandPath` directory CIDs; omitting `@host` excludes those directories.
Other entries may be local directories, directory CIDs, `/ipfs/` paths or
`/ipns/` paths. For immutable entries, `ww run` searches for `NAME.wasm`
through verified UnixFS traversal. Local directories are read with bounded
regular-file checks. Only verified absence advances the search.

A directory result, retrieval failure, malformed outcome, denied call, missing
execution grant, missing or non-directory local entry, or invalid `WW_PATH`
stops the invocation without selecting a later executable. `@host` and other
immutable entries require a `Runtime` with traversal rights. A unique image-bound
`command.executor` can execute an exact matching local candidate without
general `Runtime`. Before spawn, the CLI checks `Executor.executableCid` against
the expected binary CIDv1/raw/BLAKE3-256 of the Wasm bytes. `WW_PATH`
and disclosed directory CIDs convey no retrieval or execution authority.
`Runtime.load` remains independent of ambient search configuration.
No installer file or profile configuration is required.

Explicit operands preserve their resolution conventions independently of
`WW_PATH`. Local components are read once and loaded as bytecode. A CID,
`/ipfs/` or `/ipns/` operand with a `Runtime` grant is loaded as an immutable
`Executable` input. The Host needs permission to retrieve that source.
IPNS resolves once to an immutable target before loading. Directory operands
select immediate `main.wasm` and preserve the existing `argv[0]`. An
image-bound `command.executor` session resolves and verifies exact bytes
locally, including Kubo resolution when needed.

`ww run` never falls back to legacy command authorization after denial or
failure. Existing installations that predate the bundled policy require an
explicit policy migration; never copy a legacy welcome grant or promote its
recipient.

**Select the executable.** A bare command name such as `welcome` searches the
authenticated session's `commandPath` through `WW_PATH` as described above.
Use ASCII letters, digits, hyphens or underscores. A valid bare CID takes
precedence. Use `./welcome` for a local file named `welcome`; a filename such
as `welcome.wasm` still selects a local file. The CLI never searches other
directories or falls back to a local file when a named lookup fails.

For explicit sources, use a local regular file, a bare CID,
`/ipfs/CID[/path]`, or `/ipns/NAME[/path]`. Use `./` to select a local
CID-shaped filename. A UnixFS directory selects its immediate `main.wasm`.
An explicit `main.wasm` file uses ordinary file resolution under the active
session. For example, `ww run /ipfs/CID --namespace lab` and
`ww run /ipfs/CID/main.wasm --namespace lab` select the same executable and
pass `--namespace` and `lab` to the Cell. A missing entry or a directory at
that entry path fails resolution. The CLI reads at most 8 MiB of component data.

The CLI trusts the configured Kubo (`--ipfs-url`/`IPFS_API`, default
`http://localhost:5001`) for IPNS resolution and UnixFS path and file
retrieval. The CLI resolves an IPNS name once and appends the requested
subpath to the resulting immutable path. It checks the raw BLAKE3 CID of
the returned bytes against the active session's granted Executor before spawn.
The resolver retains the original immutable root CID, relative executable path
and UnixFS file CID. A directory operand uses the same authority checks and
child `Membrane` as an explicit file.

**Capability delegation.** Child Cells receive only explicit parent grants.
Native capability delegation is independent of CLI admission and never uses
environment descriptors or legacy command files. Application-specific
authenticated vats may still delegate their own scoped capabilities
explicitly.

**Terminal output.** When the CLI's stdout is a terminal, `ww run` sets
`WW_STDOUT_TTY=1` for that Cell invocation. If the caller also sets a nonempty
`NO_COLOR`, the CLI passes `NO_COLOR=1`. With redirected stdout it passes
neither setting. The CLI does not copy the caller's environment. These hints
describe the caller's output stream. The Cell still writes to a pipe.

**Run and wait.** The CLI passes SOURCE as `argv[0]`. For a UnixFS directory,
it passes the corresponding explicit `main.wasm` path. Arguments after SOURCE
pass to the Cell verbatim, including flag-like arguments. The CLI requests
piped stderr, waits for successful spawn and initialization, then pumps stdin,
stdout and stderr concurrently.
Native stdin EOF closes child stdin. The CLI retains the owning `Process`
through completion and output EOF, then returns the WASI exit status. Closing
the connection releases the command’s ownership when the Host detects the
disconnect. A missing grant, incompatible Host or failed RPC produces a native
diagnostic on stderr.

With Kubo and the pinned WASI toolchain installed, run
`python3 tests/test_cli_run.py` to exercise packaged owner-policy commands, streams and lifecycle.

## ww pull

On Linux and macOS builds with `--features native-pull`, acquire one verified
`linux/arm64` OCI layout into a private client-local or shared Host OCI cache.

```sh
ww pull --container rust:bookworm
ww pull --host mikel --container rust:bookworm
ww pull --container /ipfs/<cid>
```

Without `--host`, acquisition writes the client-local layout at `~/.ww/oci`
(or `WW_OCI_LAYOUT`). With `--host`, the CLI authenticates through the Host's
user Terminal and calls `ContainerStore.acquire` on the session `Membrane`.
The session must carry the independently granted `ContainerStore` capability;
Runtime or an execution grant does not imply it. The Host reports acquisition
denial separately from execution denial. The Host applies its configured
acquisition boundaries (supported image profile, default registry/endpoint and
Kubo configuration; granular registry/repository allowlists are deferred), uses
its shared content-deduplicated Host OCI cache and attributes acquisition to
the committed `UserId`. It does not expose the Host cache path. Existing
prepared images remain executable without `ContainerStore` authority.

`--container` selects OCI content. No `--wasm` or `--glia` flags are accepted.
Registry references accept ordinary shorthand with a configurable default
registry. `WW_DEFAULT_REGISTRY` defaults to `docker.io`; `WW_REGISTRY_ENDPOINT`
overrides the selected registry origin; `WW_OCI_LAYOUT` overrides the local or
Host cache path. Local acquisition prints the immutable pinned reference,
selected manifest digest, platform, layout path and transfer counters. Remote
`--host` acquisition prints the same identities and counters without exposing
the Host layout path. The command acquires and verifies bytes only. It does
not prepare an archive or grant execution; `--host` performs only the ordinary
authenticated Terminal login for that acquisition request. Cache capacity,
bounded concurrency, LRU eviction and active-workload protection remain
separate Host cache-management work; per-user quotas and bandwidth limits are
deferred. Runtime preparation and transparent `ww run` acquisition remain a
separate execution-integration slice; this command does not prepare images.

Registry origins require HTTPS. Loopback IP literals may use HTTP for a local
registry. `/ipfs/<cid>` references identify one UnixFS directory root
containing a standard OCI layout: `oci-layout`, `index.json` and
`blobs/sha256`. Local acquisition uses Kubo at `--ipfs-url` (or `IPFS_API`);
remote acquisition uses the Host's configured Kubo. Acquisition selects one
unique `linux/arm64` layout root and manifest, retrieves only that platform's
JSON objects and layer blobs, preserves exact compressed layer bytes, and
stores them in the same private layout as registry pulls. Missing or
malformed layouts, platform mismatches, altered blobs and diff-ID mismatches
fail without publishing a selectable index entry. An interrupted pull leaves
only a reserved partial object, which retry removes while reusing verified
blobs. Acquisition never prepares or executes an image.

`--port` without `--host` is refused. `--host` and `--port` follow the Host
selection rules used by `ww run`; `--ipfs-url` still configures Kubo for Host
PeerID resolution and local IPFS acquisition. Remote registry and IPFS
references follow the Host's existing configuration.

## ww boot

Start a Wetware node in the foreground.

```
ww boot [OPTIONS] [MOUNT...]
```

Ordinary startup requires no native-upgrade admission and does not depend on
native journal integrity. Managed FHS capture still validates ownership and
excludes concurrent FHS writes until local capture completes.

Every positional argument is a mount: `source[:target]`.
Without `:target`, the source is mounted at `/` (image layer).
With `:target`, the source is overlaid at that guest path.
Directory targets merge recursively; files and other type replacements use the later source.
Operations keep argument order, including repeated and overlapping targets.
Local sources include `.`, `./path`, `/absolute/path`, and `~/path`. Use a
complete bare CID or `/ipfs/<CID>[/subpath]` for immutable content. An
`/ipns/<name>[/subpath]` mount resolves once during startup. Use `./name`
to select a local name. Bare `ww boot` uses the
installed FHS at `~/.ww/fhs`, independently of CWD. `--fhs-root` or `WW_FHS_ROOT`
selects another root directory. Use `--root-cid <CID>` for a complete immutable
UnixFS image. Select only one of `--fhs-root` (including `WW_FHS_ROOT`),
`--root-cid`, `--stem`, and `--ipns-stem`. The installed image is captured only
when selected. The Host never imports private `~/.ww` as its root.

Each epoch applies namespace overlays from explicit `--namespace-root` paths,
then positional overlays in argument order. A Stem head must select a
materialized image. With no overlays, the effective root retains the exact
selected CID. PID0 comes from `/boot/kernel.wasm` in the effective tree. Missing
or invalid kernels fail preparation.

To migrate a deployment that relied on installed files below a Stem, materialize
a complete image before updating the Stem. Move a positional CID that designated
the full image to `--root-cid`. Move a complete local directory to
`--fhs-root`. Add `--namespace-root "$HOME/.ww"` when you intend to mount those
namespace images. Host-owned publisher configuration remains independent of
namespace overlay selection.

Stock PID0 activates a [trusted policy Cell](capabilities.md#stock-policy-cell)
when the effective FHS contains `/boot/auth.wasm`. The policy can read its
own configuration from other layers. Review the [delegated capabilities](capabilities.md#stock-delegation)
before mounting a policy. Stock PID0 shares the public `peerId` and keeps node
signing private. An absent policy leaves the user Terminal disabled.
A failed policy blocks startup or retires the running generation.

Stock discovery is enabled by default when the effective FHS provides
`/boot/discovery.wasm` and the Host supplies its discovery capabilities.
`--discover <ADDR>` overrides `WW_DISCOVER`; the default endpoint is
`228.8.8.8:8822`. An effective FHS that omits the component, discovery whiteout
masking, or an explicit `--discover off` / `WW_DISCOVER=off` disables Host
multicast and observer work and PID0 Cell launch. The effective endpoint is
passed to the discovery Cell as `WW_DISCOVER`. Multicast traffic stays on the
selected interface generation with outgoing UDP TTL 1; discovery-initiated
connections use stock libp2p SmartDial with QUIC preference and native TCP
fallback, and the OS selects the outbound unicast route. Advertisements
disclose the stable Host PeerID and eligible listener transport suffixes, not
application, tenant, account or grant data. The default endpoint uses a
reserved RFC 5771 section 13 multicast address per Go Circuit precedent; TTL 1
limits forwarding but does not prevent local conflicts. Choose a site-selected
multicast endpoint to avoid local conflicts. See
[discovery transport](discovery-transport.md).

Targets must be absolute and canonical: no trailing slash, repeated slash, `.`,
`..`, or control characters. Root mounts require directories. Files require an
explicit target. Source paths reject symlink traversal. A colon separates the
source from its target and cannot appear in a source operand.

All local sources are captured in one bounded batch before publication. The
resulting retained source CIDs and targets replay unchanged after Stem updates.
Editing local paths after capture does not update the running deployment.
See [local snapshots](local-snapshots.md) for exclusions, limits, and failure behavior.

### Options

| Flag | Default | Description |
|------|---------|-------------|
| `--listen <MULTIADDR>` | TCP and QUIC on IPv4 and IPv6, port `2025` | libp2p swarm listen address; repeatable. Also reads comma-separated `WW_LISTEN`. Every requested address must bind successfully. |
| `--identity <PATH>` | `~/.ww/identity` | Ed25519 identity file path. Also reads `WW_IDENTITY` env. |
| `--insecure-ephemeral` | off | Allow ephemeral identity fallback if identity file is missing (insecure; for quick trial runs). |
| `--http-listen <ADDR>` | none | Enable WAGI HTTP server (e.g. `127.0.0.1:2080`) |
| `--http-dial <GRANT>` | none | Grant outbound HTTP to a DNS name, IP address, CIDR, `*.example.com`, or `*`. Repeat for additional grants. Each grant accepts an optional port. |
| `--with-http-admin <ADDR>` | `127.0.0.1:2026` | Local HTTP admin endpoint (`/healthz`, `/readyz`, `/version`, `/metrics`, `/host/id`, `/host/addrs`); set `off` to disable (case-insensitive). Also reads `WW_HTTP_ADMIN`. A non-loopback address exposes unauthenticated host diagnostics. |
| `--discover <ADDR>` | `228.8.8.8:8822` | IPv4 multicast discovery endpoint, or `off` to disable stock discovery. Overrides `WW_DISCOVER`; an explicit value accepts only a multicast IP address and a nonzero port. Also reads `WW_DISCOVER` when the component is present. |
| `--native-profile <PATH>` | off | With `native-cells`, select one private [prepared profile](native-cells.md#run-one-prepared-profile) for this foreground boot. |
| `--fhs-root <PATH>` | `~/.ww/fhs` | Installed root directory, captured once when selected. Requires an absolute path or `~/path`. Also reads `WW_FHS_ROOT`. |
| `--root-cid <CID>` | none | Select a complete immutable UnixFS image. |
| `--wasm-debug` | off | Enable WASM debug info for guest processes |
| `--executor-threads <N>` | `0` | Executor worker threads (0 = auto-detect, one per CPU core) |
| `--runtime-cache-policy` | `shared` | `shared`: same WASM bytes share Executor. `isolated`: always fresh. |
| `--ipfs-url <URL>` | `http://localhost:5001` | IPFS HTTP API endpoint. Also reads `IPFS_API` env. |
| `--stem <ADDR>` | none | Atom contract address (hex, 0x-prefixed). Enables authoritative deployment following. |
| `--ipns-stem <IPNS_NAME>` | none | Follow an IPNS name as the authoritative deployment Stem. Conflicts with `--stem`. |
| `--ipns-routing-url <URL>` | `http://localhost:8080` | Kubo Gateway listener for raw HTTP Routing V1 records. Also reads `IPFS_ROUTING_API`. |
| `--rpc-url <URL>` | `http://127.0.0.1:8545` | Trusted Ethereum node. Remote RPC requires HTTPS. HTTP requires a loopback IP address. |
| `--ws-url <URL>` | `ws://127.0.0.1:8545` | Atom event endpoint for optional advisory pre-finality preparation. Authoritative following uses HTTP polling through `--rpc-url`; event subscriptions are not required for correctness. |
| `--chain-id <N>` | none | Expected Ethereum chain ID (decimal). Required with `--stem`. |

`network.http.dialer` is null when the operator supplies no `--http-dial` grants.
The Host checks the initial URL and each redirect. The Host connects directly
and retains the URL hostname for HTTPS certificate verification.

| Grant example | Authorized destination |
|---------------|------------------------|
| `metrics.internal:8443` | Exact DNS name on port 8443. The grant trusts DNS for that name, including Host-local, link-local, and private addresses. |
| `10.4.3.2:8080` or `10.4.0.0/16:8080` | An IP literal in the URL on port 8080, matching the address or range. A DNS name resolving into the range still needs a hostname grant. |
| `[fd00::1]:8443` or `[fd00::/64]:443` | An IPv6 literal in the URL matching the address or prefix on the specified port. |
| `*.example.com:443` | The domain and its subdomains on port 443, restricted to public connection addresses. |
| `*` | Any hostname or IP literal with a public connection address. |

Grants are additive. For example, `*` plus `metrics.internal:8443`
permits public destinations and the internal service on port 8443.
A grant without a port matches any port. A grant with a port matches the
URL's effective port, including the default port for HTTP or HTTPS.
A bare IPv6 address or prefix has no port restriction. For example,
`fd00::443` grants that address on any port. Use `[fd00::1]:443` to
grant port 443 at `fd00::1`. The parser clears host bits in CIDR grants,
so `10.4.3.2/16` grants the full `10.4.0.0/16` network.
Quote wildcard grants in the shell, for example `--http-dial '*.example.com:443'`.

Existing Atom boot commands and daemon definitions must replace
`--confirmation-depth` with `--chain-id`. For a managed Atom daemon, use
`ww daemon uninstall` and `ww daemon install` with the updated boot options.
See [Stem coordination](images.md#stem-coordination) for the trust model.

### WAGI request limits

The WAGI listener shares 64 in-flight request slots and 64 MiB of request-body
capacity across all routes. Each request body can contain up to 16 MiB.
Before reading the body, the listener reserves one slot and the declared body
length. An empty body needs zero bytes. A body of unknown length reserves
16 MiB, so four such uploads can exhaust the byte budget.

If either reservation fails, the caller receives `503 Service Unavailable`
before the listener collects the body or spawns a Cell. A body that exceeds
the per-request limit receives `413 Payload Too Large`. A client disconnect
after dispatch leaves the slot with the RPC task until Cell cleanup completes.
If the Host loses cleanup confirmation, the slot stays unavailable for the
lifetime of the WAGI listener.

### Examples

```sh
# Installed state, independent of current directory
ww boot

# Dev mode (current directory as the root)
ww boot --fhs-root "$PWD"

# HTTP endpoint with outbound access
ww boot . --http-listen 0.0.0.0:2080 --http-dial api.example.com

# Admin metrics on a custom local port
ww boot . --with-http-admin 127.0.0.1:3030

# Explicit identity path + image layers
ww boot --identity ~/.ww/identity ./images/app /ipfs/QmDataLayer

# Run from IPFS
ww boot --root-cid <CID>

# Targeted local file and directory snapshots
ww boot ./kernel.wasm:/boot/kernel.wasm ./config:/etc/myapp

# Select PID0 through an immutable file override
ww boot /ipfs/<file-cid>:/boot/kernel.wasm

# Atom-backed deployment lifecycle
ww boot . --stem 0x1234...abcd --chain-id 1 --rpc-url https://rpc.example.com

# IPNS-backed deployment lifecycle
ww boot --ipns-stem k51qzi5uqu5... --ipns-routing-url http://localhost:8080
```

Installation consumes authenticated release payloads.
Files under `/bin` do not execute merely because they are present.

The IPNS Stem accepts canonical Base36 names, legacy base58 Peer IDs, and
`/ipns/`-prefixed forms. It is not an `/ipns/...` image mount. The Stem follows
signed record changes and revokes the deployment at signed EOL when no valid
replacement exists.

Kubo 0.33 does not expose Routing V1 on the Gateway by default. Configure and
restart Kubo before using a named boot mount, an IPNS namespace, an IPNS Stem, or a Host-owned publisher:

```sh
ipfs config --json Gateway.ExposeRoutingAPI true
```

Use the Gateway listener, normally port 8080. Port 5001 is the administrative
RPC listener and does not serve this path. Wetware does not fall back to Kubo's
`name/resolve` or `name/publish` APIs for host-owned IPNS records.

### Environment variables

| Variable | Set by | Description |
|----------|--------|-------------|
| `WW_IDENTITY` | user | Default identity file path |
| `WW_LISTEN` | user | Comma-separated libp2p listen multiaddresses; also accepted through repeatable `--listen` |
| `WW_FHS_ROOT` | user | Installed FHS baseline directory; accepts an absolute path or `~/path` |
| `WW_CELL_MODE` | guest caller (optional) | Application-defined value. The Host passes it through. See [listener inputs](../README.md#cell-modes). |
| `IPFS_API` | user | Default IPFS HTTP API endpoint |
| `IPFS_ROUTING_API` | user | Kubo Gateway listener for HTTP Routing V1. Default: `http://localhost:8080`. |
| `WW_HTTP_ADMIN` | user | Admin listener address, or `off` to disable it |
| `WW_DISCOVER` | user | IPv4 multicast discovery endpoint, or `off` to disable stock discovery. `--discover` overrides this value. The effective endpoint is forwarded to the discovery Cell. |
| `WW_COMPILE_WORKERS` | operator | Positive compiler worker count. Missing or invalid values use half the available CPUs, clamped to 1–4 workers. |
| `WW_CWASM_DIR` | operator | Override the [installed compilation cache](#installed-compilation-cache) with a trusted directory. |
| `WW_CWASM_DISABLE` | operator | Set to `1` to disable both automatic and explicit caching. Unset or `0` uses normal selection. |
| `WW_CWASM_CACHE_MAX_BYTES` | operator | Wasmtime cache cleanup threshold in bytes (default: `335544320`). This is a soft limit, so leave filesystem headroom. |
| `WW_OCI_IMAGE_ID` | operator | Optional operator-supplied OCI image identity reported by `/version`; the Host does not independently determine the container runtime digest. |
| `RUST_LOG` | user | Host-side tracing verbosity |
| `WW_LOG_FORMAT` | user | Host log format: `auto` (default), `compact`, or `json` |
| `WW_OTLP_ENDPOINT` | user | Opt-in local OTLP/HTTP trace endpoint; absent disables export |
| `WW_TRACE_SAMPLE_RATIO` | user | Eligible Cell root sampling probability, `0` through `1`; enabled default `0.01` |
| `WW_TRACE_MAX_SPANS_PER_SECOND` | user | Sampled span admission cap, `1` through `10000`; default `100` |
| `NO_COLOR` | user | A nonempty value disables ANSI color in Host logs |

### Installed compilation cache

On macOS and Linux, `$HOME/.ww/bin/ww` reuses compiled components across
`boot`, `image check` and `image upgrade`. This includes the per-user daemon.
The default directory is `$HOME/.ww/.ww-wasmtime-v1`, outside the FHS.
Wasmtime manages compatibility and asynchronous cleanup. A change to the
Host, compiler, target, configuration or component can cause a cold start.
A rollback can reuse compatible entries. Authentication and admission still
apply to the original inputs.

Treat cache files as executable code. Wasmtime checks compatibility but
does not authenticate cached code. Use a trusted local filesystem. All native
software with the account's filesystem authority shares that trust. Give
separate services separate accounts and homes. Never share a cache with an
untrusted writer or restore one from an untrusted backup.

Both `$HOME/.ww` and the automatic directory must belong to the account
and have mode `0700`. The parent keeps files private if Wasmtime recreates
a missing directory with the process umask. Stop the Host before removing
the cache. The Host rejects symlinks, foreign or writable-by-others ancestors, and
macOS ACLs that grant extra access. Root-owned ancestors are allowed.
Local mounts and image uploads reject files under the reserved name
`.ww-wasmtime-v1` even with caching disabled. Keep this directory out of
uploads made with older tools. Cells receive no cache preopen.

Privileged processes, independent installation verifiers, release tools and
other binaries do not select an automatic directory. `WW_CWASM_DIR` keeps
the existing explicit behavior. The operator must protect that directory
and exclude it from image inputs. If cache setup fails, compilation continues
without persistence. See [cache metrics](observability.md) for the startup
state, successful hits and stores, and possible persistence failures.

### Host logging

Host diagnostics go to stderr, leaving stdout for command results. With
`WW_LOG_FORMAT=auto`, an interactive **stderr** selects compact structured text;
redirected stderr selects newline-delimited JSON. Redirecting stdout alone does
not change the format. `compact` and `json` override format selection without
changing filtering. Compact output uses ANSI only on a terminal when `NO_COLOR`
is absent or empty. JSON never adds ANSI color.

Without a valid `RUST_LOG`, internal targets (`ww`, `atom`, `cache`, `cell`, `ipfs`,
`membrane`, `rpc`, `stem`) default to `warn` on a terminal and `info` when stderr
is redirected. The `ww::listener` target defaults to `info` on both, so a terminal
shows effective bound addresses during startup. A valid `RUST_LOG` replaces these defaults, including target and
span-field directives. For example:

```sh
WW_LOG_FORMAT=json RUST_LOG=ww=debug,rpc=info ww boot 2>host.jsonl
NO_COLOR=1 WW_LOG_FORMAT=compact ww boot
```

Each JSON line contains `timestamp`, `level`, `target`, `line`, and `fields`.
Recognized event codes select a literal `fields.message` and typed contract
fields. Approved numeric and boolean fields retain their JSON types. Other values,
including interpolated messages and arbitrary strings, are redacted.

When available, `span` contains the current span's name and safe fields. The
formatter reserves `span.name` for the span name (`cell` for a Cell span).
ExecutorPool owners use numeric `span.owner_id`; ordinary children use
`span.cell_id`; managed RPC workers use `span.rpc_id`. VAT and stream handlers use
`span.connection_id`. These identity namespaces are distinct and local to one
Host process. `cell_name`, `name`, protocol names, and service names remain
available to existing span-field filters but are redacted in output.

Ancestor spans are not repeated in a `spans` list. Filtering can remove span
context, and separately spawned tasks need explicit span propagation. RPC spans
describe connections, not the caller that opened them.
See [async tracing ownership](runtimes.md#async-tracing-ownership) for propagation
and filtering boundaries.

Unknown, empty, or non-Unicode `WW_LOG_FORMAT` values fall back to `auto` and
produce a warning, subject to `RUST_LOG`. The warning does not echo the value.
Errors recorded as `dyn Error` retain bounded source relationships with redacted
messages. Both output formats enforce the same field and record limits, including
when TRACE is enabled. See the [operational logging contract](logging.md) for event
codes, privacy policy, correlation fields, error chains, and migration rules.

This policy covers Host tracing. Interactive shell rendering, progress output,
and direct PID0 stderr keep their existing behavior; PID0 isolation remains #755.
Ordinary child stderr produces one metadata-only summary: TRACE after EOF and
reader join, or WARN for an incomplete drain. Summaries include the Host-assigned
`cell_id` even when the child span is filtered, and never include guest output.
See [ordinary child stderr](logging.md#ordinary-child-stderr) for completion and
cleanup semantics. Issue #155 remains open for per-record guest-output requirements.

Trace export accepts only an HTTP loopback IP endpoint with path `/v1/traces`.
Credentials, query strings, DNS names, and redirects are not supported.
Invalid configuration disables export and emits event `111`. Keep `cell` and
`ww` INFO spans enabled in `RUST_LOG` to retain the Cell lifecycle boundaries.
The [local observability recipe](observability.md) documents sampling, queue
bounds, shutdown behavior, and the Grafana incident walkthrough.

## ww image check

Check whether the effective FHS satisfies the current Host's static PID0 boot
requirements without starting a deployment.

```sh
ww image check [OPTIONS] [SOURCE[:TARGET] ...]
```

The command uses the `ww boot` mount parser, source capture, composition, and
kernel preparation and exclusive root selection. The selected root is followed
by explicit namespace overlays and ordered positional mounts. Bare
`ww image check` checks the installed image without implicitly mounting CWD.
Local paths and immutable overlay inputs follow the same rules as `ww boot`.

| Flag | Default | Description |
|------|---------|-------------|
| `--fhs-root <PATH>` | `~/.ww/fhs` | Installed baseline directory; also reads `WW_FHS_ROOT`. |
| `--root-cid <CID>` | none | Select a complete immutable UnixFS image. |
| `--namespace-root <PATH>` | none | Host-only root containing `etc/ns` configuration; repeatable. |
| `--identity <PATH>` | `~/.ww/identity` | Identify a host-owned `ww` namespace; also reads `WW_IDENTITY`. Read only when publisher ownership must be determined. |
| `--stem <ADDR>` | none | Read one finalized Atom head; conflicts with `--ipns-stem`. |
| `--ipns-stem <NAME>` | none | Read one verified IPNS head; conflicts with `--stem`. |
| `--ipns-routing-url <URL>` | `http://localhost:8080` | Routing V1 endpoint; also reads `IPFS_ROUTING_API`. |
| `--rpc-url <URL>` | `http://127.0.0.1:8545` | Trusted Ethereum node. Remote RPC requires HTTPS. HTTP requires a loopback IP address. |
| `--chain-id <N>` | none | Expected Ethereum chain ID (decimal). Required with `--stem`. |
| `--ipfs-url <URL>` | `http://localhost:5001` | Kubo API endpoint; also reads `IPFS_API`. |
| `--json` | off | Print the complete successful result as JSON. |

```sh
# Check installed startup state
ww image check

# Check a complete local image or targeted overrides
ww image check ./image
ww image check ./kernel.wasm:/boot/kernel.wasm ./config:/etc/myapp

# Check immutable content and report identities as JSON
ww image check /ipfs/<directory-cid> --json
ww image check /ipfs/<file-cid>:/boot/kernel.wasm

# Check the composition for one authoritative head
ww image check --stem 0x1234...abcd --chain-id 1 --rpc-url http://127.0.0.1:8545
ww image check --ipns-stem <name> --ipns-routing-url http://localhost:8080
```

Success reports the effective root CID, kernel source-file CID, exact-byte
kernel runtime CID, `wetware-composer-v1` profile, SHA-256 composition hash,
static validation result, and completed stages. The source-file CID identifies
the UnixFS file. The runtime CID identifies the verified WASM bytes using
CIDv1/raw/BLAKE3-256; it is not the Composer hash profile.

JSON fields are `effective_root`, `kernel_source`, `kernel_runtime`,
`composer_profile`, `hash_algorithm`, `static_validation`, `stages`, and
`retained_roots`. `hash_algorithm` is `sha2-256`; `static_validation` is `PASS`
on success. `stages` lists `source-resolution`, `filesystem-composition`,
`kernel-selection`, `verified-component-bytes`, and
`production-p3-static-validation`. Exit status is zero only after all validation
stages succeed.
Failures produce a nonzero exit status and identify the failing stage; partial
results are not successful checks.

The check resolves and verifies sources, composes the effective FHS, selects
`/boot/kernel.wasm`, verifies its UnixFS bytes and size, compiles the component,
and validates the production P3 imports, exports, transport, readiness, and
static command linker. A missing or invalid requested head fails without
substituting an installed-baseline-only image.

Unlike `ww boot`, the check reads one authoritative head and does not follow
later changes. IPNS checks read the persisted ordering floor without advancing
it. An unexpired persisted IPNS head takes precedence over a network fetch,
matching initial boot selection. A later boot can observe a different head or
changed local content.

Authoritative-head lookup has a 30-second deadline. Namespace resolution uses
boot's existing per-name deadlines and bootstrap fallback. If a
configured namespace still has no resolved source, the check fails instead of
reporting a partial image. `ww boot` can continue in a degraded state or retry
while following a Stem. These availability differences do not change static
validation of identical frozen inputs.

For a `ww` namespace with a Peer ID and bootstrap CID, the check reads the Host
identity to determine publisher ownership. If the Host owns that name, the
resolved namespace must already match the configured bootstrap. Otherwise the
check fails because `ww boot` selects the immutable CID configured for publication.
The check does not perform that publication. Use explicit immutable mounts when
the required publisher state is unavailable.

The command is non-executing, but it is not read-only. It can retrieve remote
immutable content, import local snapshots, insert Kubo blocks, publish composition
CARs, acquire recursive pins, write the Wasmtime compilation cache, and create
temporary local files. It does not publish namespace/IPNS state, instantiate
PID0, execute guest start functions or `/bin` files, grant root Membrane
authority, advance deployment epochs, commit readiness, or start runtime services.

Kubo pins are CID-based and do not identify independent owners. The check
therefore retains Kubo pins, including acknowledged source and effective-root
pins, rather than issuing compensating unpins. `retained_roots` reports known
retained roots; interrupted or uncertain publication can leave additional pins
or blocks. Existing owners keep their content. Operator cleanup requires
separate knowledge that no owner needs the content.

Capture and composition use the existing [snapshot limits](local-snapshots.md#bounds)
and [Composer limits](composer-v1.md#supported-inputs-and-limits). Cancellation
waits for local capture cleanup; a blocked filesystem syscall has no hard
cancellation deadline. Cancellation does not roll back Kubo imports or pins.
There is no offline mode: missing blocks can trigger remote retrieval.

A passing check establishes static compatibility only. It does not establish
guest startup, root graft, readiness, routes, Cap'n Proto semantics, or application
behavior. Use runtime readiness and application checks after starting the Host.

## `ww healthcheck`

Probe the admin endpoint without relying on shell tools. This is suitable for
exec probes in the distroless deployment image.

```sh
ww healthcheck
ww healthcheck --ready
ww healthcheck --ready --expect-git-sha "$EXPECTED_SHA"
ww healthcheck --ready --require-cache-enabled
```

| Flag | Default | Description |
|------|---------|-------------|
| `--admin <ADDR>` | `127.0.0.1:2026` | Admin listener to probe; also reads `WW_HTTP_ADMIN` |
| `--ready` | off | Probe `/readyz` instead of `/healthz` |
| `--expect-git-sha <SHA>` | unset | Also require `/version` to report the exact source revision |
| `--require-cache-enabled` | off | Also require `/version` to report an enabled persistent Wasmtime cache with at least one hit or store |
| `--timeout-secs <N>` | `2` | Per-request timeout |

The command prints `ok` and exits zero only when every requested check passes.

## ww image materialize

Compose a complete FHS image for publication through an Atom or IPNS Stem.

```text
ww image materialize (--fhs-root PATH | --root-cid CID) [SOURCE[:TARGET] ...]
```

Select one explicit base. `--fhs-root` takes an absolute local FHS path outside
the `/ipfs` and `/ipns` namespaces.
Apply local paths or immutable `/ipfs/` sources from left to right. A whiteout
descriptor must be a whole-root overlay. The command uses the same Composer,
recursive Kubo retention, and static PID0 validation as `ww image check`.
Stdout contains one CID on success. Diagnostics and retained pin details go to
stderr. `--ipfs-url` or `IPFS_API` selects the Kubo API, which defaults to
`http://localhost:5001`.

Failure produces no CID on stdout. An error after import can leave blocks or
shared pins in Kubo. The command cleans up local staging and leaves shared
pins in place so another owner can keep using them.

Use the CID with an existing [Stem publisher](images.md#materialize-an-image-for-a-stem).
The operator controls the separate pointer update and the lifetime of the Kubo
pins. Static PID0 validation grants no release attestation.

## ww image whiteout

Author one Composer whiteout layer and retain it in Kubo.

```text
ww image whiteout [OPTIONS] PATH...
```

Each `PATH` is a guest path to remove, absolute and canonical, following the
[Composer whiteout profile](composer-v1.md#opt-in-whiteout-profile). At most
128 non-overlapping paths apply, and the descriptor block stays within 64 KiB.

`--payload <CID>` attaches an optional UnixFS directory payload that Composer
merges after the removals. The payload must already be present in the
configured Kubo. `--ipfs-url` or `IPFS_API` selects the Kubo API, which
defaults to `http://localhost:5001`.

```sh
whiteouts=$(ww image whiteout /boot/discovery.wasm)
root=$(ww image materialize --root-cid "$base" "/ipfs/$whiteouts")
```

Stdout contains one descriptor CID on success. Invalid paths, excessive
counts, an invalid payload CID, and a payload that is not a retrievable
directory fail before the descriptor is stored, with no CID on stdout. An
error after storage can leave the descriptor block or shared pins in Kubo;
the command leaves shared pins in place so another owner can keep using them,
and unpinned blocks remain subject to GC.

Authoring validates path syntax and the payload CID format only. Composer
validates the payload DAG fully at composition time. Use the CID as a
whole-root overlay for `ww boot`, `ww image check`, or `ww image materialize`;
never publish it as a Stem head. See
[authoring a whiteout descriptor](images.md#author-a-whiteout-descriptor).

## ww push

Publish a built image tree to IPFS.

```
ww push [PATH] [OPTIONS]
```

Requires at least one regular `bin/*.wasm` file. Imports the tree using the same
rules as local runtime image mounts. It does not select an entrypoint, rename
components, or modify the input tree. Kubo pins the imported directory by default.

The `CID:` line identifies the imported directory root. It does not identify
only the contained WASM bytes or a deployment. The command does not update Atom
or IPNS. Removed flags `--stem`, `--rpc-url`, and `--private-key` are rejected.

| Flag | Default | Description |
|------|---------|-------------|
| `--ipfs-url <URL>` | `http://localhost:5001` | IPFS HTTP API endpoint |

`PATH` defaults to the current directory. `--help` prints command help. See the
[image lifecycle](images.md#build-and-publication) for a complete example and
the files excluded from publication.

## ww keygen

Generate a new Ed25519 identity.

```
ww keygen [--output PATH]
```

Without `--output`, prints the base58btc secret key to stdout and peer ID to
stderr. `--output` creates a private key file and refuses an existing path.

```sh
ww keygen --output ~/.ww/identity   # create only; never replace an existing key
```

## ww doctor

With `native-cells`, use `ww doctor --native-profile /absolute/profile.json`
to check only the [operator profile](native-cells.md#run-one-prepared-profile)
and local assets. A failed native check returns a nonzero exit status.
The command can populate the private cache. Boot checks execution-generation
compatibility of the selected kernel and policy. The profile check launches no
workload.

Check the development environment for required and optional tools.

```
ww doctor
```

Verifies Cargo and the pinned native WASI P3 toolchain. The toolchain check
includes Rust nightly, `rust-src`, WASI SDK, `wasm-component-ld`, LLD, and
`wasm-tools`. The command also checks optional Kubo and Ollama installations.
Exit 0 if all required checks pass.

## ww install

Install the Host, baseline FHS and separate Host and caller identities without service registration or
name publication. Existing installations permit only the same recorded artifact.
Use `ww upgrade` to replace the Host binary and `ww image upgrade` to change the FHS.

```sh
ww install [--release CID] [--check] [--json]
```

Use `ww install --release <RECORDED_ROOT>` to authenticate the exact recorded
package and restore missing owned software. Bare `install` uses the running
executable and existing FHS; their bytes must match the ownership receipt.
Neither path changes accepted native provenance. Installation also writes the
regular executable `~/.ww/bin/glia` forwarder and refuses unrelated, symlinked,
hardlinked or altered content at that path. Host upgrade/rollback and image
upgrade/recovery repair a missing or non-executable shim. Missing native proof requires explicit baseline repair
before a changed upgrade. Fresh installation requires an authenticated release
or signed bootstrap handoff. Automatic channel discovery awaits provisioning.
`--trusted-release-keys` supplies the independent keyring. See
[installation](installation.md).

## ww image upgrade

Apply a signed upgrade to the installed default FHS. The command preserves
active deployments and namespace configuration. It never replaces or restarts
the Host. `ww image update` remains a compatibility alias.

```sh
ww image upgrade [--release CID] [--check] [--json]
```

Run the installed Host. The command verifies signed metadata, exact payload
bytes, and production static compatibility. It retains complete before/after
baselines for recovery and reports activation as false. Existing namespace
configuration can shadow changed paths and retains its publication policy.
Repeat `ww image upgrade` after interruption to recover the recorded transaction
before requesting a different release. Without `--release`, both upgrade commands
use the [configured release channel](installation.md#separate-software-and-service-operations)
and share persisted IPNS and signed release sequences.

`ww image upgrade --check` lists only additions, replacements and removals
without installing files. After an upgrade, restart the Host to activate the
new image.

Both upgrade commands write summaries to stderr. On a terminal, the image
heading uses bold text in the default foreground color. A diamond (◇) marks
an available change and a check mark (✓) marks an applied change. A nonempty
`NO_COLOR` disables styling. Redirected stderr omits styling and markers.

Use `--json` for the full structured report on stdout. Both spellings of the
image command retain `"operation": "image update"`.

## ww upgrade

Replace the native Host binary through `UpgradeCoordinator`. The installed
FHS stays unchanged.

```sh
ww upgrade [--timeout-secs N] [--json]
ww upgrade --release CID --timeout-secs N [--json]
ww upgrade --rollback --timeout-secs N [--json]
ww upgrade [--release CID] --check [--json]
ww upgrade --repair-baseline --release INSTALLED_CID --timeout-secs N [--acknowledge-missing-rollback] [--json]
```

Managed replacement supports GNU ARM64 Linux/systemd and ARM64 macOS LaunchAgents. Each adapter
uses the effective service definition, confirmed old-process exit, bounded restart,
and the existing loopback `/readyz` endpoint. An originally stopped service stays
stopped. Unsupported configuration refuses before mutation. Unmanaged automatic
replacement is disabled; there is no `upgrade run` subcommand.

Channel upgrades default to 300 seconds. Explicit CID changes, rollback,
recovery and repair require a positive explicit timeout. Exact-artifact no-ops
preserve accepted provenance and need no restart budget. `--check` authenticates
and verifies candidate bytes without replacing installed software. Rollback
preflight (`--rollback --check`) remains unavailable.

A pending recognized journal takes precedence over new selection. Recovery
preserves authenticated before/after obligations, rollback bytes, and durable
journal-last cleanup. For authenticated bootstrap recovery, the shell uses the
internal `--recover-only --release RECOVERY_EXECUTABLE_CID --timeout-secs N` form.
The CID authenticates the helper's exact executable; the journal determines the
recorded recovery generation.

`--repair-baseline` authenticates installed bytes and archives damaged native
metadata without replacement or service restart. A known valid transaction must
use ordinary recovery. If historical rollback cannot be authenticated, explicit
`--acknowledge-missing-rollback` is required. The result reports the archive,
historical rollback availability, and `live_ready: false`. Damaged records and
retained artifacts remain available to the operator.

Ordinary startup does not require a startup contract or consult the native journal.
Missing signed provenance still blocks native replacement. No repair invents release
authentication from an ownership hash or locator. See [native upgrades](native-upgrades.md).

## ww uninstall

```sh
ww uninstall [--check] [--json]
```

Remove owned software and daemon registration. Preserve identity, keys,
namespaces, application data, logs, signed state, and recovery evidence.
Unknown or altered owned software causes refusal before removal. There is no
purge flag or recursive deletion of `~/.ww`.

## ww daemon

`daemon install` shares `boot` options and positional mounts:

```sh
ww daemon install --identity /absolute/key --listen /ip4/127.0.0.1/tcp/2025 \
  --http-listen 127.0.0.1:2080 --ipfs-url http://localhost:5001 ./image
ww daemon uninstall [--check] [--json]
```

Registration requires existing identity and startup paths. It freezes local
paths and persists selected options without importing images, generating keys,
or updating FHS. Fresh registration is disabled and stopped; identical owned
registration preserves enabled/running state. A different existing definition
requires explicit removal first. `--check` and `--json` are also supported by
`daemon install`. Use native platform tools for start, stop, restart, and login
activation; see [service activation](installation.md#separate-software-and-service-operations).

Systemd and launchd registrations invoke `ww boot`. Registrations that still
invoke `ww run` fail at startup with this release. Upgrades do not rewrite those
definitions or resume interrupted registrations from the old format. Operators
must replace old startup invocations in separately managed services and scripts.
Rolling back a Host while keeping a `boot` registration requires a rollback
executable that supports `boot`.

Removal checks stop/unload and disable results, verifies stopped state, retains
an exact configuration backup, then removes registration. Failure preserves
registration or reports the remaining state. Software and private state remain.

The removed `perform` hierarchy has no compatibility aliases.

## ww ns

Manage namespaces (IPFS mount layers).

### ww ns list

List configured namespaces.

### ww ns add

Add or update a namespace.

```
ww ns add <NAME> [--ipns KEY] [--bootstrap /ipfs/CID]
```

Writes a config file to `~/.ww/etc/ns/<name>`. Selection changes on the next
Host invocation. Configuring `ww` with the Host's own IPNS name and a bootstrap
CID enables publication of that target at startup; the edit does not publish or
restart the current Host.

### ww ns resolve

`ww ns resolve <NAME> [--ipns-routing-url URL]` verifies the signed namespace
record using the same lookup and bootstrap policy as the namespace resolver.
The gateway defaults to `http://localhost:8080`; `IPFS_ROUTING_API` overrides
that default. See [named boot layers](images.md#named-boot-layers) for the trust
anchor and replay policy.

## ww oci import

OCI release import is disabled. Current releases do not package `oci/image.tar`.
The command refuses before download, stdout export, or container runtime loading,
including when `--cid` or `--stdout` is supplied. Legacy unsigned OCI archives
cannot bypass release authentication.

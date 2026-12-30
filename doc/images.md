# Image Layout

Each wetware image follows a minimal FHS convention:

```
<image>/
  boot/
    kernel.wasm        # PID0 component, required in the final effective FHS
  bin/
    <name>.wasm        # named application component
    status.wasm        # status component used by the shipped Rust PID0
  svc/                 # optional application content; not composed automatically
```

The Host selects PID0 from `boot/kernel.wasm` in the effective application root.
An overlay can omit that path and keep the selected root’s kernel.
The shipped Rust PID0 consumes `bin/status.wasm` from the same root. An
application-specific composition selects its own component paths. The shipped
Rust PID0 does not automatically load components produced by `ww build`.

## Build and publication

The image lifecycle is:

```text
source project -> ww build -> canonical image tree -> ww push -> published content root
```

For a generated project, run these commands from the repository root after
installing the [native P3 toolchain](cli.md#native-wasi-p3-toolchain) and starting
Kubo:

```sh
cd examples
ww init greeter
ww build greeter
ww push greeter
```

The scaffold uses `../../std/system` and `../../capnp`. Build compiles and
validates the project's single WASM artifact, then writes `greeter/bin/greeter.wasm`.
The resolved project directory name determines the filename. Building from inside
`greeter` with `ww build` produces the same path. No `boot/` directory, `main.wasm`
alias, image manifest, or image-root CID is generated.

The project directory is the image tree. `Cargo.toml`, `build.rs`, source files,
the Cap'n Proto schema, and any supporting content remain ordinary files there.
`target/` holds intermediate build output.

Push imports files using the existing local-image importer. The importer excludes
entries named `target`, `.git`, `.gitignore`, and `Cargo.lock` at every depth.
Other regular files, including project source and configuration, are included.
Empty directories and special files are omitted. Symlinks are followed; Unix
metadata is not preserved. Keep private files outside the image tree.

Push requires at least one `bin/*.wasm` file and accepts multiple named components.
It does not modify the input tree or generate executable aliases. The `CID:` line
reports Kubo's wrapped UnixFS directory-root CID, which identifies the imported
paths and file content. Kubo's default import behavior pins this root. Repeated
imports of unchanged content under the same Kubo settings yield the same root.

The directory-root CID differs from the identity of a contained executable.
`Executor.executableCid()` returns the binary CIDv1/raw/BLAKE3-256 of the
exact Wasm component bytes. Kubo's file CID uses its own import encoding. A deployment
can compose this directory with other layers into a different effective root.
Push neither creates a deployment nor updates Atom or IPNS.

`ww boot /ipfs/<root-cid>` mounts the published tree. Component loading remains
the responsibility of the selected PID0 or application composition. Publication
alone does not make the shipped Rust PID0 launch `bin/greeter.wasm`.

## Check an effective image

`ww image check [SOURCE[:TARGET] ...]` composes and statically validates the same
effective image that boot preparation uses. It reports the effective root,
selected kernel file, and exact-byte runtime identities without executing PID0.

```sh
ww image check
ww image check ./kernel.wasm:/boot/kernel.wasm ./config:/etc/myapp
ww image check --root-cid <directory-cid> --json
```

The installed FHS supplies the default root. `--root-cid`, `--stem`, and
`--ipns-stem` select complete materialized UnixFS roots. An authoritative Stem
check observes one head. `ww boot` follows changes. Both commands select the
kernel from the effective image after explicit overlays.

Checks can retrieve content and write snapshots, Kubo blocks, pins, and compiled
cache artifacts. Kubo pins remain after checking because the backend does not
distinguish independent owners. Passing does not prove runtime readiness or
application behavior. See the [command reference](cli.md#ww-image-check) for
options, output, cancellation, and retention limits.

## Rust PID0 boot flow

The shipped Rust PID0 reads `bin/status.wasm`, loads the component, registers
`/status`, passes a narrow `Membrane` with `peerId` and `Stat`, and commits kernel readiness. The Rust PID0 does not
evaluate an init directory.

## Mount sources

Mounts can be local paths or IPFS paths. Multiple mounts are merged
as layers (later mounts override earlier ones):

| Form | Example |
|------|---------|
| Local directory | `./std/status` |
| Local file at target | `./kernel.wasm:/boot/kernel.wasm` |
| Local directory at target | `./config:/etc/myapp` |
| IPFS path | `/ipfs/QmAbc123...` |
| IPNS path | `/ipns/k51qzi5uqu5...` |
| Layered | `ww boot /ipfs/<directory-cid> ./my-overlay` |

[Wetware Composer v1](composer-v1.md) merges ordinary UnixFS directory DAGs.
It preserves unchanged subtree CIDs and exact UTF-8 names. HAMT directories and
inputs outside the documented profile limits fail explicitly.

Targeted mounts use `source:/guest/path`. Files require explicit targets.
Root mounts accept directories or the whiteout descriptor described below.
Targets must be absolute and canonical. Directory
collisions merge recursively, while other collisions replace the earlier entry.
Strict target ancestors retain metadata and cannot traverse symlinks.

Local sources require explicit `.`, `./`, `/`, or `~/` syntax. Bare values must
be complete CIDs. Local sources are [captured once](local-snapshots.md), verified,
and retained before deployment. Empty directories survive capture; symlinks and
special files fail. Root snapshots exclude `target`, `.git`, `.gitignore`, and
`Cargo.lock`; targeted directory snapshots include those names. The `ww push`
importer described above remains separate.

### Whiteout overlays

Pass `/ipfs/<descriptor-cid>` to `ww boot` or `ww image check` to apply a
[Composer whiteout layer](composer-v1.md#opt-in-whiteout-profile). An explicitly configured namespace can select the same CID. A
descriptor must occupy a whole-root overlay position. Subpath selection and non-root targets fail. The layer removes the
specified inherited paths, then merges its optional UnixFS payload. Regular
UnixFS names such as `.wh.example` remain ordinary entries.

Withdrawing the overlay restores the inherited tree: composition without the
descriptor reproduces the selected root identity, and a later layer or the
descriptor payload can recreate a masked path without restoring its removed
descendants. Masking removes the directory entry, not the blocks: the masked
content stays retrievable by CID until its own pins are removed.

### Author a whiteout descriptor

`ww image whiteout` encodes one canonical descriptor, stores it in the
configured Kubo, and retains it recursively. It prints the descriptor CID and
fails before storing anything when the paths are invalid or the payload is
not a retrievable directory.

```sh
# Disable the bundled discovery service without rebuilding the base image.
whiteouts=$(ww image whiteout /boot/discovery.wasm)

# Mask and recreate one subtree in a single layer.
payload=<a UnixFS directory CID already in Kubo>
whiteouts=$(ww image whiteout --payload "$payload" /etc/service)
```

Use the CID as a whole-root overlay for `ww boot`, `ww image check`, or
[`ww image materialize`](images.md#materialize-an-image-for-a-stem), and never
publish it as a Stem head. The command reference
([`ww image whiteout`](cli.md#ww-image-whiteout)) documents retention,
failure, and validation limits.

Masking the bundled `/boot/discovery.wasm` component disables discovery for the
composed image, and withdrawing the overlay restores ordinary activation. The
stock FHS includes the component and Host/PID0 honor an effective whiteout
without fallback ([discovery transport](discovery-transport.md)).

### Materialize an image for a Stem

On the publisher's Kubo, apply the whiteout descriptor and any other overlays
to the intended base. Save the CID only if the command succeeds.

```sh
root=$(ww image materialize --root-cid "$base" "/ipfs/$whiteouts" ./config:/etc/myapp)
```

Composer consumes whiteouts during materialization. The retained root is one
UnixFS image. Publish the exact binary CID bytes through the Atom owner's
`setHead(bytes)` transaction or set the signed IPNS record value to
`/ipfs/$root`. Use the deployment publisher's existing identity and routing
service. For independent repositories, export the complete closure with
`ipfs dag export --progress=false "$root"` and import the CAR at the receiver.
Check that export and import succeeded before updating a pointer that depends
on that copy. The composition CAR used internally is only a delta against its
available input blocks.

Boot the result via the Stem with no overlays to preserve its exact CID. Kubo
pins are shared per repository. Manage retention on the publisher independently
from any Host deployment cleanup. Overlay composition adds no release attestation.

### Named boot layers

A privileged `/ipns/KEY[/path]` mount and a namespace's `ipns=KEY` trust
the public key identified by the operator's configured Peer ID or libp2p-key
CID. The Host fetches the raw IPNS record from HTTP Routing V1 and checks its
signature, signer and signed end-of-life (EOL) against the Host clock.
Namespace records must select one immutable `/ipfs/CID`. A CLI mount can
select a path within the signed immutable tree. DNSLink names and recursive
IPNS bindings are rejected for these layers. To use content discovered through
DNSLink, configure its independently authenticated immutable CID.

Selection occurs once per startup. The frozen CID remains selected through
later epoch changes. Expiry at selection fails the lookup. TTL does not extend
the signed EOL. Namespace and CLI mount selection share a per-publisher record
under `~/.ww/ipns/privileged/`. The Host locks the publisher's history and
commits the signed sequence and value before using the selected path. A restart
or the stored record's expiry does not reset that history. Both paths reject
lower sequences and conflicting values at the same sequence. A valid record
can repeat the same binding. To restore an earlier CID, the publisher can sign
that CID with a higher sequence. `ww ns resolve` and `ww image check` check
the stored sequence and value without advancing them. Configure
an immutable CID when boot must select one particular revision. A temporary
routing outage permits a namespace's locally configured immutable bootstrap.
Invalid signatures, expired records and invalid bindings fail boot even when
a bootstrap exists.

`--ipns-stem` follows signed changes and retains its separate ordering floor
and expiry policy. After each accepted head, the Host applies explicit namespace
overlays followed by the frozen positional overlays. Positional overlays keep
highest precedence even if their source paths change or disappear.

Bare `ww boot` captures the installed `~/.ww/fhs` root independently of CWD.
`--fhs-root` or `WW_FHS_ROOT` selects another root directory. Use
`--root-cid <CID>` to boot a complete immutable image. The root selectors are
mutually exclusive. Positional inputs are overlays.
The Host selects PID0 exclusively from `/boot/kernel.wasm` in the effective root.

A valid image that omits the kernel can inherit the installed path through
ordinary composition. A selected symlink, wrong type, malformed or incompatible
component, oversized file, or corrupt block fails preparation. Missing or
unavailable selected content never triggers an alternate-kernel fallback.
The effective root CID, source-file CID, runtime CID, and authority epoch remain
distinct identities. The persistent Host PeerId does not depend on kernel bytes.

## Installed host layout

`ww install` and `ww image upgrade` separate private host state from
the local image root:

```
~/.ww/
  identity              # private node identity
  etc/ns/               # host-only namespace configuration
  logs/                  # host logs
  run/                   # host runtime state
  ipns/
    follow/*.record      # durable signed follower ordering floors
    privileged/*.record  # shared namespace and CLI mount history
    publish/*.record     # durable signed records for the default publisher
  fhs/                   # publishable local image root
    boot/kernel.wasm     # PID0 selected through effective-root composition
    boot/auth.wasm       # bundled user Terminal owner policy
    boot/discovery.wasm  # default-on discovery Cell, opt-out supported
    bin/status.wasm      # status component used by the shipped Rust PID0
    bin/welcome.wasm     # command Cell in new packages, absent in v0.2.0
```

The generated default service selects `~/.ww/fhs` as its root and
preserves explicit image arguments as CLI overlays. The service reads
`~/.ww/etc/ns` through a separate host-only
configuration argument. The service does not mount `~/.ww` as an image.

`image upgrade` changes only the owned baseline and retains recovery bytes. It
does not restart the Host, alter namespaces, or advance an authoritative head.
Fresh installation does not create a `ww` namespace publisher.

Put intentional local image content under `~/.ww/fhs`, or pass an explicit
image path to `ww daemon install`. Do not put private host state in an image
root because Kubo can store, pin, and provide every imported file.

## Stem coordination

The operator selects an Atom contract with `--stem`, the expected Ethereum
chain ID with `--chain-id`, and a trusted Ethereum node with `--rpc-url`.
The operator can run the node or delegate chain reads to a provider. Remote
RPC requires HTTPS with certificate and hostname verification. HTTP requires
a loopback IP address such as `127.0.0.1` or `[::1]`.

On each poll, including boot, the Host checks `eth_chainId` against
`--chain-id`. The Host requests the node's `finalized` block and calls
`Atom.head()` on the configured contract at that block hash with
`requireCanonical: true`. The node vouches for finality, canonicality, and
the call result. R2 performs no independent consensus or state-proof
verification. A node without these RPC features cannot supply a deployment.
Authentication and RPC verification failures produce an error. On a
running Host, deployment retries and keeps the last accepted deployment.

When the Atom Source returns a changed head, deployment advances its host-local
epoch and publishes `root: None`. Deployment terminates PID0 while it composes
the selected root and frozen overlays and validates the selected kernel.
Deployment waits for teardown, swaps `CidTree`, publishes the rooted epoch,
and starts the replacement. Contract events can prewarm a candidate.
The Atom contract sequence remains private to the Source.

`--ipns-stem <name>` selects an IPNS record instead of an Atom contract. The
two flags are mutually exclusive. Wetware fetches the raw signed record through
Kubo HTTP Routing V1 and validates it locally. A valid new `/ipfs/<cid>` value
uses the same revoke, prepare, swap, and replacement path described above.

The signed record's EOL is authoritative. Transport failures before EOL keep
the current image active. EOL without a valid replacement emits
`InvalidHead`, removes the rooted epoch, and terminates PID0. An expired
persisted value does not seed boot, although its signed ordering floor remains
durable. See [deployment.md](deployment.md#ipns-stem) for ordering and recovery
semantics.

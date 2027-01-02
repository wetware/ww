# Native OCI images

Linux and macOS use the same local OCI reader and prepared archive
format. The default build includes offline verification, preparation
and the identity adapter. It excludes the registry client and writer.
Keep acquisition, preparation and execution under separate Host policy.
The current prepared-profile path never pulls or prepares an image
during login or execution.

## Execution identity

The root CID identifies the [portable image](../../doc/designs/runtime-pull.md#portable-image-identity).
The target Host selects one branch. Use the
[ContainerImage contract](../../capnp/system.capnp) for the selected
manifest and platform `linux/arm64`. A verified OCI descriptor or config
may omit the ARM variant or specify `v8`. Neither changes the wire text.

| Value | Meaning |
| --- | --- |
| Repository and tag | Mutable distribution lookup under separately authorized source policy |
| Pinned reference | Repository plus SHA-256 of exact top-level index or direct manifest bytes |
| Root CID | CIDv1/raw/SHA2-256 of the exact root index or direct manifest bytes |
| Manifest CID | CIDv1/raw/SHA2-256 of the exact selected manifest bytes |
| Config and ordered layer digests | The manifest's dependencies, verified together with the ordered expanded diff IDs |
| Store SHA-256 and length | One exact prepared archive under the approved preparation profile |

Use `digest_cid` on `VerifiedImage.root_digest` to obtain the root CID.
For a direct manifest, the root and manifest CIDs match. For an IPFS
source, the UnixFS directory CID identifies the layout separately.

`pinned` splits a fully qualified reference into repository and digest.
It checks syntax only. A digest alone cannot distinguish an index from a
manifest. Use `VerifiedImage::container_image` after verification or
`DescriptorRecord::container_image` for the prepared descriptor.
For an independently approved profile, use
`ContainerImage::from_digest(manifest_digest, platform)`.
`manifest()` returns a `cid::Cid` by value. Supply its `to_bytes()` as
the binary manifest field. The binary prefix is `01 55 12 20`, followed
by the original 32 digest bytes. Never hash the digest text or reserialize
the manifest. Decode requests with `ContainerImage::from_wire`.

The Host must resolve exactly one approved profile within the current
grant. Bind acquisition evidence, distribution pin, platform, configuration,
store length and hash, launch policy, principal and resource ceilings
independently. Reject missing or ambiguous matches. An adapter checks
representation only. Neither a decoded CID nor a matching tag grants
retrieval or execution. A future importer can address the original
manifest bytes in the selected Host's IPFS store using this raw CID.
This crate neither opens an IPFS node nor provides block retrieval.

## Public acquisition

Enable the optional `registry` feature explicitly for the acquisition
worker and the `acquire` example. The feature makes code available.
The Host must separately authorize each source and control network
destinations. An endpoint override maps one authority and allows other
authorities to resolve directly. It does not enforce an allowlist.

Use the blocking `Registry` client on a blocking worker. Supply an explicit
platform, a fully qualified repository and either a tag or a SHA-256 pin.
The client defaults to the named registry's HTTPS origin. A trusted caller
can map a registry authority to another HTTPS origin with `with_endpoint`;
loopback IP literals may use HTTP for a local registry. The core has no
provider table. For example, an operator can map
`docker.io` to `https://registry-1.docker.io`.

`Reference::parse(input, default_registry)` normalizes ordinary shorthand
such as `rust:bookworm` to `docker.io/library/rust:bookworm`, applies the
standard `:latest` default when no tag or digest is present and classifies
`/ipfs/<cid>` roots without network I/O. Normalization does not resolve,
authenticate or authorize acquisition.

```rust,no_run
use native_oci::{Registry, verify_cached};
use std::path::Path;

fn acquire(cache: &Path) -> anyhow::Result<()> {
    let mut registry = Registry::new()?;
    let pull = registry.pull(cache, "ghcr.io/astral-sh/uv:latest", "linux/arm64")?;
    let image = verify_cached(cache, &pull.image.reference, "linux/arm64")?;
    assert_eq!(image.manifest_digest, pull.image.manifest_digest);
    Ok(())
}
```

A tag always triggers an online manifest request. `Pull.image.reference`
pins the exact top-level bytes. For an index, `manifest_digest` identifies
the selected platform manifest. The layout admits both pins together.
Retain the pins separately from the mutable tag. A digest identifies bytes
and carries no publisher trust or execution authority.

`verify_cached` accepts pins only. It opens no connection and rechecks every
selected descriptor, compressed layer SHA-256 and ordered uncompressed
diff ID. A digest pull also reuses admitted local content, but can contact
the registry on a miss. Use `verify_cached` when offline behavior is required.
`VerifiedImage` describes verified bytes. Both `prepare` and `prepare_to`
validate filesystem semantics. An image can exceed preparation limits
even after successful acquisition.

### Storage and recovery

Give `pull` an empty or dedicated private OCI layout directory under a
trusted parent. Keep it outside published FHS paths. The caller must
exclude untrusted writers. A nonblocking directory lock serializes pulls.
Readers select only complete pins from `index.json`. All images share
`blobs/sha256/<hex>`. The original bytes preserve numeric owners, modes
and links. No unpacking, remapping, Kubo publication or tag database
occurs during acquisition.

Retry an interrupted pull with the same pin. Verified blobs survive,
and the next writer discards the reserved `.ww-oci-partial` file and
restarts that object. The index changes by rename after verification.
An interrupted tag resolution can select a newer image on retry. If an
admitted root blob is missing, a pinned pull requests the exact digest
and checks its media type, length and SHA-256. Offline reads fail. Corrupt
cache entries fail verification. Remove the affected object under exclusive
operator control before retrying online. There is no eviction, power-loss
durability guarantee or cross-pull storage quota. The caller owns retention
and must limit aggregate storage and concurrent work.

### Limits and transport

- Use [OCI Distribution](https://github.com/opencontainers/distribution-spec/blob/main/spec.md)
  manifest and blob GETs. Support anonymous reads and
  [Bearer challenges](https://docs.docker.com/reference/api/registry/auth/)
  for repository pull access. No private credentials, proxy configuration,
  credential helpers, token persistence or cleartext production endpoints.
  Tokens stay on the registry origin. Only use trusted registry endpoints
  and network policy suitable for registry-selected token and redirect URLs.
- At most seven requests per object including redirects and challenge
  retries, plus one anonymous token exchange. Connect timeout 15 seconds,
  request timeout 300 seconds. Limit token responses to 64 KiB and each
  JSON object including the layout index to 1 MiB.
- At most 32 plain or gzip OCI layers, 1 GiB total layer input, 4 GiB
  total expanded data per acquisition or offline verification. Hash layer
  streams without storing expanded files. The same image selection and
  configuration checks apply to acquisition and preparation.
- `Pull.downloaded_bytes` counts successful object bodies. `reused_bytes`
  counts selected object bytes served from disk. Neither includes HTTP
  framing, redirects or authentication. The `acquire` example reports
  these values and elapsed time for local qualification.

## Shared local layout acquisition

`LayoutPlanner::start(oci_layout, index, platform)` validates one unpinned
OCI 1.0 layout `index.json` and selects a unique `linux/arm64` branch.
When `index.json` lists multiple manifests directly, `layout_index()`
returns its descriptor. Store the exact `index.json` bytes under that
descriptor before reading dependencies. The selected descriptor must
specify the platform. When the layout references a single index blob,
that blob supplies the root bytes instead. The planner rejects multiple
index descriptors and layouts that mix index and manifest descriptors.
Use `next_descriptor` and `feed` to retrieve only the required JSON objects.
A completed `LayoutPlan` lists the root, manifest, configuration, ordered
layers and diff IDs. It performs no I/O itself.

`LayoutCache::open(path)` reuses the same locked blob cache, atomic
`.ww-oci-partial` staging and `index.json` publication as registry pulls.
`contains`, `store`, `adopt_partial` and `read_json` operate on
`ObjectDescriptor` values while preserving exact blob bytes. Call
`verify_and_commit(root, reference, "linux/arm64")` only after all planned
blobs exist: it verifies the complete descriptor graph, compressed layer
digests and expanded diff IDs before adding the root and selected descriptors
to `index.json`. Failure leaves prior selections unchanged. Neither type
grants acquisition or execution authority.

## Local preparation

Use `prepare(path, reference, platform)` for a small in-memory snapshot or
`prepare_to(path, reference, platform, destination)` for a file-backed store.
Both verify a local OCI image layout offline. Supply
a trusted directory path, a repository with an independent SHA-256 pin, and
`linux/arm64`. No registry, daemon, Kubo, caller-supplied host mount or
execution grant participates. The repository name labels the result. A digest
does not authenticate the publisher.

### Preparation profile

- Select one pinned manifest or one pinned index with exactly one matching
  Linux ARM64 manifest (variant absent or v8). Check the configuration
  independently. For a direct manifest, `index_digest` records the same pin
  as `manifest_digest`.
- Accept OCI 1.0 layouts, schema 2 OCI indexes and manifests, OCI image
  configuration and 1–32 plain or gzip tar layers. Verify every selected
  descriptor size and SHA-256, then every expanded layer against the ordered
  configuration diff IDs. Ignore annotations, history, author and creation
  time. Reject unrecognized configuration keys. Preserve `Env`, `Entrypoint`,
  `Cmd`, `WorkingDir`, `Labels` and `User` as data. Accept only absent, empty, `0` or
  `0:0` users. Host policy independently binds execution settings.
- Accept ustar and GNU headers for regular files, directories, symlinks
  and hard links. Preserve numeric UID/GID, mode including sticky bits,
  and second-resolution mtime. Numeric IDs take precedence over textual
  names. Preserve an explicit root directory. Otherwise use 0:0, mode
  0755 and mtime 0. Only `prepare_to` accepts and preserves set-ID bits.
- Accept one local PAX record of up to 4 KiB per entry with unique
  `path` and/or `linkpath` fields. Validate effective paths after applying
  overrides. Require relative UTF-8 paths, at most 180 bytes and 32
  components, with explicit effective parent directories. Reject duplicate
  paths in a layer, traversal and names that cannot fit the output ustar
  header after prefixing.
- Preserve symlink targets verbatim, including absolute guest paths.
  Require mode 0777. Never follow guest links on the host. Require hard
  links to earlier same-layer regular files with matching metadata. Share
  the staged payload even if a later layer replaces the original path.
  Emit each hard link after its target with a store-relative target name.
  Select the first surviving path in lexical order whose store-relative
  name fits the 100-byte ustar link field. Defer aliases that sort before
  that file. Reject a group with multiple paths if none fits.
- Reject devices, FIFOs, sparse files, additional GNU timestamps,
  binary numeric fields, global PAX records, xattrs, ACLs and other
  unsupported metadata. Reject unsupported modes or ownership values.
- Apply empty regular `.wh.NAME` and `.wh..wh..opq` entries to inherited
  paths before merging the current layer. Replacing a directory with a
  non-directory removes its descendants.

### Preparation limits

| Per preparation | `prepare` | `prepare_to` |
| --- | ---: | ---: |
| Selected blob bytes including JSON | 32 MiB | 640 MiB |
| Expanded layer bytes | 64 MiB | 1,792 MiB |
| Single file | 64 MiB | 192 MiB |
| Input headers, including PAX records and removals | 16,384 | 32,768 |
| Store bytes | 72 MiB | 1,792 MiB |

Limit the layout version file to 4 KiB and each JSON input to 1 MiB.
The supervisor accepts at most 32,768 output headers. Reserve four for
`rootfs`, the image root, `images` and the descriptor. At most 32,764
merged nodes remain. The serialized descriptor must fit in 1 MiB.
Charge every filesystem entry against a 32 MiB metadata budget. Reserve
768 bytes per entry for index slots and overhead, four path copies and
one link target. Retain the charge after whiteouts and replacements.
The header count bounds guest inodes plus at most one synthetic root.
`prepare` also holds the expanded spool and output in memory.

`prepare_to` writes two staging files. Limit the sum of expanded and
output bytes to 3 GiB during writes. Check allocated blocks against the
same limit before publication. A cooperative 180-second deadline covers
the preparation, including stream reads and writes. The metadata budget
estimates index memory. Host must bound process memory, enforce a hard
timeout for blocked I/O, reserve disk capacity and account for concurrent
jobs and retained stores. Use a quota-backed directory for hard block
limits. A memory-backed filesystem also charges file data to memory.

## Determinism and provenance

For a fixed profile, reference, selected content and platform, both
preparation paths produce identical bytes where their limits overlap.
The original reference appears in the descriptor. Changing only a
repository label changes the archive hash even though the filesystem
entries and executable CID stay the same. Selecting the same manifest
directly instead of by index also changes the root and descriptor paths.
These paths incorporate the top-level digest. This framing lets the
supervisor check the exact distribution reference. Preserve it until
producer, supervisor, Host and launcher agree on a new format and pins.
Do not use the store digest as the executable CID or treat a reference
label as evidence that the publisher supplied those bytes.

## Consumer contract

Both paths emit the same deterministic ustar format with an embedded
`images/<pin-hex>.json` descriptor and `rootfs/<pin-hex>/`. The embedded
descriptor carries content identities and configuration. It grants no
permission to execute, change ownership on the host or exercise set-ID
privileges. Consumers must preserve numeric ownership, modes and link
identity or refuse the image. Require a separate runtime policy for
privileges and a private writable overlay per Cell.

`prepare` returns a `PreparedImage` with private bytes. Retain
`store_digest()` in trusted state. For a small offline copy, call
`verify_copy` with that pin and use the returned snapshot.

`prepare_to` returns the store SHA-256. Pass a new, non-hidden file name
under a dedicated, trusted directory with mode 0700. Exclude untrusted
writers. A nonblocking directory lock serializes preparations there.
The importer streams expanded bytes to an anonymous file. It checks each
diff ID before reading the layer's headers. It writes the merged archive
to the reserved `.ww-oci-store-partial`, sets mode 0400 and links the
completed file into place without replacing an existing path. The next
exclusive writer removes interrupted staging. Retry with the original
pin. This protocol covers process interruption. Power-loss durability
remains unqualified.

For a protected file of up to 1,792 MiB, `verify_store(file, size, expected)`
checks the exact length and `sha256:<hex>` against independent pins
without any OCI layout. It returns the same handle at byte zero. Open
a trusted regular file read-only, exclude concurrent writes and consume
that handle. A handle cannot prevent mutation of the underlying inode.
The supervisor must still authenticate the bytes it interprets.

Retain the digest independently of the archive. The owner can change
file permissions. Protect the store throughout use and verify transported
copies against the trusted digest before consuming them. Reopening a
mutable path loses the checked snapshot. The `prepare` example takes the
layout, pinned reference, platform and destination in that order.

The `alpine` example takes a layout and a new destination under a trusted
parent. It stages both files together and renames the directory after
verification. A process kill can leave an unselected temporary directory.
The example provides no crash-durable cache or garbage collector.

## Admission and qualification

The importer preserves the supported numeric metadata. The current
supervisor profile requires IDs below 65,536, a complete mapping and
a null image User. Reject incompatible profiles before execution.
The Host must account for the immutable input, staging, retained store,
supervisor snapshot, private overlays and any guest memory. Enforce
aggregate limits across concurrent and delegated work. Under
[#1383](https://github.com/wetware/ww/issues/1383), independently qualify
mapping, device and network restrictions, privilege policy, writable
quotas, cleanup, crash recovery and isolation before admitting untrusted
jobs. Continue charging quarantined resources until teardown is verified.
Distribution and operator approval for native binaries remain separate.

Run the offline suite and the loopback registry fixtures separately.

```sh
cargo test --locked -p native-oci
cargo test --locked -p native-oci --features registry
```

The two tests in `tests/official.rs` are ignored by default. Provision
the pinned OCI layouts separately. Set `WW_OCI_ALPINE_LAYOUT` and
`WW_OCI_RUST_LAYOUT` to real directories, reserve at least 3 GiB plus
filesystem overhead in private temporary storage, then run offline.

```sh
cargo test --frozen --release -p native-oci --test official -- --ignored --test-threads=1
```

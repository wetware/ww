# Public release formats and private publication

`release` defines release authentication, descriptors, consumer freshness and
offline package construction. Private `wetware/infra` owns official publication
policy, the sole durable `Owner`, journal, recovery, Kubo announcement and signing
workflow. Production publication remains held. This extraction authorizes no
credential provisioning, deployment or activation.

## Map v1

A Map block is canonical DAG-CBOR `[1, {entries...}]`. Its CID is
CIDv1 / DAG-CBOR (`0x71`) / SHA-256 (`0x12`, 32 bytes).
Keys are exact UTF-8 strings. No Unicode normalization occurs.
Values are null, Boolean, signed i64, text, bytes, CID links, lists, or nested
string-key maps. CID links use tag 42 and a zero-prefixed binary CID.
The binary CID decoder consumes the full input and requires an exact round trip.
A link is a content identity; it does not authenticate or retain its target.

| Limit | Value |
| --- | ---: |
| Encoded block, including envelope | 1,048,576 bytes |
| Depth, excluding envelope | 32 |
| Total map entries, including nested maps | 4,096 |
| Total list elements, including nested lists | 16,384 |
| UTF-8 bytes per key | 1,024 |

Depth counts edges from the root map, which has depth zero. Empty containers
at depth 32 are accepted; their children would exceed the limit. The envelope
consumes neither map/list counters nor depth. The 1 MiB block limit follows
the existing composer profile and remains below the 2 MiB transport bound.
Golden files in `crates/ipfs/tests/fixtures/map` freeze the profile, bytes,
and CIDs.

The decoder rejects nonminimal integers/lengths, indefinite lengths, floats,
unsupported tags, duplicate or out-of-order keys, non-string keys, invalid
UTF-8, unknown envelope versions, trailing data, and exceeded limits. It checks
lengths and collection budgets before allocating decoded collections.
Canonical wire ordering follows encoded-key length then encoded-key bytes,
not ordinary string order. See the [DAG-CBOR specification](https://ipld.io/specs/codecs/dag-cbor/spec/).

`Map::get`, `iter`, `insert`, and `remove` operate on validated inline values.
Updates clone the bounded representation and return new Maps. Nested maps and
lists use ordinary Rust `BTreeMap` and `Vec` values, without structural sharing.
The entire Map encodes into one block. Iteration uses UTF-8 lexical order and
returns at most 4,096 entries. `from_entries` bounds ingestion even for an
unbounded iterator.
`encode` and `cid` are fallible. `persist` and `load` use an explicit async
`Blockstore`; `load` bounds acquisition and verifies the returned bytes.
The supplied store must honor its byte limit before allocating content.
Logical operations and Map destruction have no storage, pin, or cleanup effect.
CID equality is specific to this format; it is not promised across future
inline/tree representations. There is no guest WIT API or lazy traversal.

### Relationship to future persistent collections

`Value` is a versioned inline storage profile, not a universal Wetware value
model. This Map is not the definitive persistent-collection API explored in
[#698](https://github.com/wetware/ww/issues/698). Persistent Maps, bit-partitioned
vector tries, and other IPLD-backed collections may require different value
types, representations, APIs, and lifetime contracts.

That architecture will be revisited under #698 after the release/upgrade MVP.
The future work must evaluate reuse or evolution of this inline implementation
before introducing an independent Map. This foundation selects neither a
general value model nor a future collection API.

### Single-block link decoding

`ipfs::map::inline_v1::links(bytes)` returns links from one bounded inline-profile
value or version-1 Map envelope. The helper preserves both accepted forms,
including standalone lists that are not Map envelopes. It does not verify a
block's CID, walk a DAG, establish closure or decide retention.

Package DAG-CBOR decoding still requires a Map envelope. The public package
implementation does not substitute the broader inline-profile decoder.

## Crate and executable boundary

| Component | Owner and interface |
| --- | --- |
| `release` default features | `auth`, `descriptor`, authenticated selection and consumer freshness |
| `release` feature `package` | `Metadata`, `prepare`, `finalize`, `Package`, CAR/tree transfer functions |
| `ipfs` | Map, CID identity, pure `ipns` records, bounded CARv1 framing and Kubo/IPLD transport |
| `cell::packaging` | Production FHS component validation and staging |
| `ww` | Host deployment `Publisher`, `RecordStore`, `Republisher`; compatibility reexports |
| Private `ww-release-package` | Preparation, signing, finalization and offline transfer orchestration |
| Private `ww-release-publisher` | Official metadata/sequence policy, stage planning, single durable Owner and announcement |

`ww::release::{auth,descriptor}`, `ww::packaging`, and the pure items under
`ww::ipns` reexport the same types and functions. The extraction removes
`ipfs::release`, including its 11 public Owner/policy declarations. This is an
intentional pre-1.0 API removal. No public journal or publication-policy adapter
replaces that module.

Private infra depends on `release` and `ipfs` at one exact public Git revision.
It does not depend on root `ww` or its embedded-guest build prerequisites.
The package feature still uses Cell/Wasmtime for production FHS validation.
Public crates have no private dependency.

`Package` exposes `open`, `root`, `authenticate`, `fetch`, `read_block`, and `links`.
Construction and acquisition check graph closure, CID integrity, supported codecs,
canonical block formats, depth, block count and byte limits. The graph pass
bounds distinct blocks and examined edges and checks cached subtree height.
Private stage partitioning and its traversal budget remain private policy.
Acquisition does not authenticate a release; callers must supply independent
trust to `authenticate`.

Four free functions support offline transfer without adding publication policy:
`pack_tree`, `unpack_tree`, `read_car`, and `write_car`. Unsigned input trees use
the same UnixFS builder as release packages. Signed CAR export preserves the
existing release root and every reachable block. CAR import checks bounded
framing, CID integrity and exact graph closure before returning a package.
Unsigned tree materialization also bounds expanded bytes, file/directory counts,
path depth and total traversal work; shared blocks do not bypass those bounds.

The transfer profile uses one CARv1 root and deterministic encoded-CID block
ordering. It rejects duplicate, missing and unreachable blocks. CAR framing
has a separate bounded allowance above the existing 8 GiB payload budget.
`ipfs::car::{Reader,Writer,Limits}` supplies shared streaming framing. Kubo import
continues to use bounded CAR stages and its existing acknowledgement contract.
Neither CAR import nor a staging Kubo pin supplies publication retention authority.

```sh
cargo test --locked -p release
cargo test --locked -p release --features package
cargo test --locked -p ipfs
```

## Authentication and release graph

`release::descriptor::Descriptor` uses canonical versioned IPLD Map bytes.
The descriptor contains real links to the FHS and native artifacts, platform
and ABI identity, file sizes and SHA-256 digests, actual source/build provenance,
and the Host/PID0 compatibility profile. Runtime file digests differ from UnixFS
storage-root identities. Reused Host artifacts retain their actual build revision.

The graph remains acyclic: artifact roots → descriptor → `RELEASE-DESCRIPTOR`
binding → manifest → detached signature → final UnixFS transport root. The final
root directly links the descriptor as `release-descriptor` and preserves legacy
installer paths. The binding is exactly canonical descriptor CID text plus LF;
its ordinary SHA-256 entry is signed by the existing #412 Ed25519 authority.
The descriptor never includes the signature, manifest hash, or enclosing root.

### FHS inventory

`fhs-sources.json` lists each destination relative to the FHS and its build
output. To bundle an existing Cell, add its entry in path order and specify
its Make target. Run `make fhs`. The stage helper validates the kernel and
each Wasm component. It writes `target/fhs-inventory.json` beside `target/fhs/`.
Each Host archive carries the same version 1 JSON inventory and payload.
Private admission compares the five archives and runs a separately built
`stage_fhs verify INVENTORY.json FHS_DIRECTORY` before package assembly.

Package preparation checks the inventory against the exact tree. Descriptor
schema 2 replaces the named deployment fields with `deployment.files`. Each
entry binds the full `fhs/...` path, UnixFS root, byte count and SHA-256.
The outer IPLD Map version remains 1. The signed checksums must cover exactly
the same FHS paths and digests. Consumers verify directory links against the
inventory and verify reconstructed bytes before installation. The JSON file
records producer inputs. Consumers use the authenticated descriptor.

Require `boot/kernel.wasm` and `bin/status.wasm`. Sort by ASCII path and
reject duplicates, file/directory conflicts and symlinks. Each component
starts with an ASCII alphanumeric, continues with ASCII letters, digits, `_`,
`.` or `-`, and cannot end in a dot. Preserve path case and reject paths whose
ASCII case-folded files or directories collide or name one entry with
inconsistent directory case. Allow up to 60 components below `fhs/`, 255 bytes
including that prefix, 128 nonempty files, 256 MiB per file and 1 GiB total.
Hosts from before mixed-case path support reject such an inventory; use a
compatible Host/installer pair or supported fresh installation for mixed-case
source delivery. Schema 2 requires the bundled `boot/auth.wasm` owner policy in
the signed inventory; historical schema-1 packaging remains supported for the
baseline without a bundled policy. The R3 release inventory also includes
`bin/welcome.wasm` and the stock Glia tools and library sources. See
[cutover](#fresh-install-cutover).

`boot/discovery.wasm` is a production component. Component validation accepts
it in schema-2 signed inventories, installation records it as a signed FHS
file, and image upgrades can add or remove it. The stock `fhs-sources.json`
includes it in sorted path order between `boot/auth.wasm` and
`boot/kernel.wasm`, alongside the real Glia tools at `bin/glia/` built by
`glia-fhs-tools` and ordinary library sources from `glia/stdlib/` staged at
`lib/glia/stdlib/`. `std/discovery/fhs-sources.json` remains a reduced
discovery-only operator manifest staged through `make fhs-discovery`; it does
not select the stock Glia inventory.
`scripts/producer_artifacts.py validate-fhs --sources` validates against the
selected manifest. Historical schema-1 descriptors reject
`fhs/boot/discovery.wasm`.

Consumers authenticate the manifest and binding before descriptor interpretation.
Artifact selection requires a supported platform, matching compatibility profile,
and verified artifact bytes. The consumer watermark stores the raw signed IPNS
record and authenticated release proof in one locked durable state file. It
rejects lower IPNS sequences, equal-IPNS-sequence value changes, lower signed
release sequences, and equal-release-sequence descriptor changes. Expiry does not
erase either floor. Explicit historical selection authenticates and checks
compatibility without updating channel freshness state.

The shell bootstrap authenticates the signed IPNS record and the selected
manifest. The independently pinned verifier authenticates the typed descriptor, checks
compatibility, and verifies all installable bytes. Fresh installation creates
no consumer watermark. See [installation](installation.md).

## Discovery and local authority

Official ordering belongs to infra's single durable Owner. IPNS remains eventual
discovery. The Host's deployment-IPNS publisher has a separate lifecycle.

Three events have different meanings:

| Event | Meaning |
| --- | --- |
| Local commitment | The owner selects a completely retained, authenticated release and persists its immutable announcement request in the same journal transaction. |
| Delivery acknowledgement | Kubo accepted one request for the committed root. The journal can record that acknowledgement. |
| Eventual discoverability | A consumer finds the signed IPNS record and fetches its release graph. No local transaction or acknowledgement proves this event globally. |

A delayed older request can finish after a newer request and temporarily expose
an older release. Consumers with an accepted signed release watermark reject
that release. A fresh consumer has no floor and cannot prove it found the latest
signed release through IPNS alone. The tracked
[`tests/publication-negative-control`](../tests/publication-negative-control/README.md)
reproduces the delayed-write counterexample with unmodified Boxo v0.27.2 and
LevelDB. The counterexample is regression evidence, not a production incident.

## Qualification and holds

Public tests preserve canonical bytes/CIDs, signatures, provenance, strict package
closure and consumer freshness. Real FHS tests use the production Cell validator.
The public Boxo delayed-write control remains independently reproducible.

Private infra owns the 28 crash checkpoints, lock probes, journal recovery,
retention ordering, direct Kubo tests and private executable qualification.
Process-crash tests do not prove power-loss durability. Local Kubo tests do not
qualify production storage, worker isolation, credentials or public discovery.

The public `publish` workflow job remains unconditionally disabled and refuses
publication. `make publish` refuses before builds or external calls. The private
signing/publication workflow also remains inactive. Existing publication fences
and the production hold remain in force.

See [the public package handoff](release-publisher-infra-contract.md),
[authentication](release-authentication.md), and
[infra's operator contract](https://github.com/wetware/infra/blob/master/ops/vps/publisher-contract.md).


## Fresh install cutover

Keep publication on hold. Each external change requires separate approval.
Use the approved version from the [R3 release record](https://github.com/wetware/ww/issues/1093).
No separate first-run release is planned. The existing public
installer must remain usable while the candidate is under review.

1. Land the reviewed public changes. Select the final source commit on
   `master`. Require exactly one successful official producer at that SHA,
   attempt 1, with publication eligibility, tests, containers and unexpired
   artifacts. Check all five Host archives, the source archive, provenance,
   FHS inventories, the built welcome digest and the bundled owner policy
   digest. Discard earlier evidence for any changed input.
2. Pin the reviewed public validator and package crates in private tooling,
   the lockfile, both workflows and rehearsal. Qualify private admission,
   disposable signing, CAR checks, worker retention and fresh installation.
   Verify the deployed worker can authenticate schema 2. Require the private
   qualification receipt, native recovery evidence, monitoring, retention
   and Owner checks in the operator runbook.
   On clean accounts, verify the owner policy and welcome image against
   the authenticated inventory. With one persistent `~/.ww/identity`, run
   `ww boot` and `ww run welcome`, restart and repeat without manual grants.
   Separately verify refusal with an unrelated identity and after policy
   denial, including when obsolete legacy settings are present, and verify no
   independent legacy command admission remains. Rehearse
   [migration and rollback](installation.md#team-reinstall-after-cutover) on
   disposable copies. Preserve operator policy, private keys and trust
   settings. Record evidence under
   [#1085](https://github.com/wetware/ww/issues/1085).
3. Stage the four reviewed verifier binaries under a separately retained
   immutable root. Check each against independent build evidence. Fill
   `INVENTORY_VERIFIER_CID`, platform byte counts and SHA-256 values in
   a separate reviewed installer revision. Never derive pins from discovery
   or candidate metadata. Test that exact script against the published
   v0.2.0 root and a disposable inventory package on GNU Linux and macOS,
   ARM64 and x86-64. Reject a wrong pin, signature or payload.
4. While discovery still selects v0.2.0, redirect only `/install.sh` to
   the immutable reviewed installer revision. Check the HTTPS 302,
   `no-store`, script digest and a fresh public v0.2.0 install. Keep
   `/install`, DNSLink, keys and node identity unchanged. Stop on failure.
5. Recheck the approved source SHA, unused tag, receipts, artifact expiry
   and publication holds. Tag the qualified commit. With explicit signing
   and publication approval, dispatch the private official workflow once.
   The dispatch can advance `ww-release` immediately. Verify the signed
   CAR, release root, Owner commit and delivery acknowledgement. Inspect
   Owner before any retry if the result is uncertain.
6. Verify signed IPNS and fetch the retained graph independently. From an
   empty home, use the public installer without arguments. Compare installed
   digests and identity across boots. Replay the [command tutorial](tutorials/run-command.md)
   with TTY, `NO_COLOR=1` and redirection before closing issue 987. If a
   check fails, stop onboarding. Keep a compatible installer available.
   A release rollback requires approval and a higher signed sequence.

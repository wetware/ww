# Glia source-evidence schema 1

Pure `glia-library` defines the canonical source-evidence record used to carry
verified module source bytes and provenance between authenticated provisioning
and higher-level consumers. This record is provenance, not execution
authority. `BuildIdentity`, artifact-manifest encoding, remote verification and
authority boundaries remain separate host/build responsibilities.

## Digest specification

`DigestAlgorithm::Sha256V1` is the single canonical source hash specification:
SHA-256 over the exact retained source bytes with no additional framing or
domain-separation bytes. Source length is carried separately and source bytes
must be UTF-8. `Digest` has private `spec` and 32-byte `bytes` fields, exposes
spec/identifier (`sha256-v1`)/version (`1`)/bytes accessors, derives
`Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash`, has no `Default`
and no lossy `From<[u8; 32]>`. Unknown specifications and inconsistent explicit
versions reject. Debug/Display text is never a canonical encoding.

`EvidenceRecord` construction/encoding recomputes and verifies SHA-256 over the
exact source bytes (`DigestMismatch` on failure). `Snapshot::new` likewise
rejects `SourceFile` digests that do not match exact bytes, so snapshot sources
feed only verified evidence. Decoding recomputes the digest and verifies it
before returning a record; `verify_evidence` verifies both record and borrowed
evidence digests plus exact fields.

## Canonical encoding

- Domain separator: fixed bytes `glia.source-evidence\0` (21 bytes).
- No padding and no trailing bytes; all multi-byte integers are big-endian.
- Field order after the domain separator:

| # | Field | Width / encoding |
|---|---|---|
| 1 | Evidence schema version | `u16` BE = `1` (independent of digest specification version) |
| 2 | Snapshot root | `u32` BE length + exact nonempty UTF-8 bytes |
| 3 | Snapshot descriptor | `u32` BE length + exact nonempty UTF-8 bytes |
| 4 | Snapshot inventory | `u32` BE length + exact nonempty UTF-8 bytes |
| 5 | Snapshot profile | `u32` BE length + exact nonempty UTF-8 bytes |
| 6 | Module name | `u32` BE length + exact case-sensitive ASCII module name |
| 7 | Signed path | `u32` BE length + exact case-sensitive snapshot-relative `/` path |
| 8 | Digest specification identifier | `u16` BE length + exact ASCII `sha256-v1` |
| 9 | Digest byte length | `u16` BE = `32` |
| 10 | Digest bytes | 32 bytes: SHA-256 over exact retained source bytes |
| 11 | Source byte length | `u64` BE |
| 12 | Source bytes | exact source length bytes; valid UTF-8 |

`sha256-v1` carries algorithm and version atomically; there is no separate
digest-version field in this schema. Future specification bumps change the
identifier atomically (for example `sha256-v2`). Evidence schema version 1 is
independent. No normalization or case folding is applied to any field.

Module names are nonempty case-sensitive ASCII: first byte alphabetic or `_`,
remaining bytes ASCII alphanumeric or `_`. Signed paths are nonempty
case-sensitive snapshot-relative ASCII `/` paths: no leading `/`, `.`/`..`
segments, double slash, backslash, NUL/control, spaces or non-ASCII bytes.
Empty module/path and empty snapshot fields are always rejected.

Decoder length/bounds use checked arithmetic. Domain, schema, all field
lengths/bounds, UTF-8, module/path/snapshot rules, trailing/truncated framing,
digest byte length 32, exact source length and recomputed digest are validated
zero-copy before cloning any field or source bytes.

## Golden vectors

Vector 1: root `bafybeiroot`, descriptor `bafybeidesc`, inventory
`bafybeiinv`, profile `synthetic-v1`, module `Leaf`, path
`lib/glia/stdlib/leaf.glia`, source `let value = 1\n` (14 bytes), SHA-256
`ccdab916a2664126bae77709d63891fea8e32421e01f33fa9814de8abe9ba3e3`.
Record length 187 bytes:

```text
676c69612e736f757263652d65766964656e63650000010000000b62616679626569726f6f740000000b62616679626569646573630000000a62616679626569696e760000000c73796e7468657469632d7631000000044c656166000000196c69622f676c69612f7374646c69622f6c6561662e676c696100097368613235362d76310020ccdab916a2664126bae77709d63891fea8e32421e01f33fa9814de8abe9ba3e3000000000000000e6c65742076616c7565203d20310a
```

Vector 2: root `bafybeitextroot`, descriptor `bafybeitextdesc`, inventory
`bafybeitextinv`, profile `collections-v1`, module `Text`, path
`lib/glia/stdlib/text.glia`, source `let text = "é"\n` (UTF-8 bytes, 16
bytes), SHA-256
`6d20c7a34f0ae28bd7e9efdc66064d5ed2c79d7c965f683c3ca4b7d17725525d`.
Record length 203 bytes:

```text
676c69612e736f757263652d65766964656e63650000010000000f6261667962656974657874726f6f740000000f6261667962656974657874646573630000000e6261667962656974657874696e760000000e636f6c6c656374696f6e732d76310000000454657874000000196c69622f676c69612f7374646c69622f746578742e676c696100097368613235362d763100206d20c7a34f0ae28bd7e9efdc66064d5ed2c79d7c965f683c3ca4b7d17725525d00000000000000106c65742074657874203d2022c3a9220a
```

## Negative controls

Tests cover wrong domain, unsupported schema version, unknown digest
identifiers `sha512-v1`/`sha256-v2`, invalid digest byte lengths, flipped digest
bytes, source/digest mismatch, wrong source lengths (consistent mismatch,
shorter/trailing, longer/truncated), oversized root/module/source lengths
(checked bounds before cloning), invalid UTF-8 source/fields, invalid/empty
module names and paths (absolute, traversal, dot, double slash, backslash,
NUL/control, space, non-ASCII), empty snapshot fields, trailing/truncated
records, case-sensitive byte preservation without normalization, mismatched
digest handling in `from_evidence`/`canonical_bytes`/`encode_canonical`/
`verify_evidence`, and `Snapshot::new` digest mismatch rejection.

## Snapshot projection and consumer-local SourceTable

Verified snapshots can project their exact canonical evidence without
reimplementing framing:

- `Module::evidence_records` returns the module's files in signed path order.
- `Snapshot::evidence_records` (snapshot-only projection) returns all snapshot
  files in stable path/name tie order: snapshot-relative primary signed path,
  then logical module name, with each module's files in signed path order.
- `ResolvedGraph::evidence_records` preserves dependency-first
  `graph.modules()` order (path/name ties for independent modules), with each
  module's files in signed path order; it never globally re-sorts and discards
  dependency-first order.

All three projection APIs take explicit `SourceTableLimits` (`max_entries`,
per-record `max_source_bytes`, aggregate `max_total_source_bytes`) and return
`ProjectionError`. Limits and checked byte/count arithmetic are preflighted
before allocating output or cloning identities; output and module-order vectors
use `try_reserve`, module-path ordering uses in-place `sort_unstable_by`, and
failures return deterministic `Canonical`/`LimitExceeded`/`LengthOverflow`/
`AllocationFailed` with no partial output.

Each projected record is the same validated canonical `source-evidence` schema
1 record (golden vectors unchanged), enforces the digest invariant through
`EvidenceRecord` construction/encode/decode/verify, and carries no
consumer-local `SourceId`. Immutable source bytes use `Arc<[u8]>` sharing from
snapshot files through projected/cloned records and tables, independent of
`Snapshot` lifetimes; this is pure owned-byte retention with no borrow, lease
or authority and cannot prolong generation retirement behavior.

`SourceId` is an opaque table-scoped handle binding a caller-local sparse `u32`
slot (explicit legacy `Origin.source` interop via `SourceId::get`) to a private
table token. It has no public constructor/forge path, no derived/contiguous
numeric-range assumptions, and no reuse/remapping. `SourceTable::id(slot)`
returns a bound handle for a registered slot; unregistered slots return `None`.
`SourceTable::get`/`record` resolve only handles carrying the table's own token:
an ID from another table returns `None` even when its raw numeric slot matches,
never another table's evidence. `SourceTable::get_slot` provides explicit
table-bound legacy lookup with `None` for unregistered slots. `SourceId` is
never serialized in canonical evidence, cache keys or build identity.

`SourceTable` is a bounded immutable consumer-local map from `SourceId` to
owned immutable `EvidenceRecord` evidence. Construction moves validated records
(source bytes are not copied by the table), is fallible and applies explicit
caller-supplied `SourceTableLimits` (`max_entries`, per-record
`max_source_bytes`, aggregate `max_total_source_bytes`) with checked arithmetic
and `try_reserve` before internal allocation; failures return
`LimitExceeded`/`LengthOverflow`/`AllocationFailed` without a partial table or
consumed handle. Lookups borrow only from the table for the table's lifetime
and never resolve paths, read storage or consult hosts. Entries retain owned
evidence independently of snapshot lifetime and preserve exact `SnapshotIdentity`
across A/B generations; exact same bytes under distinct
snapshot/module/path/digest identity are distinct evidence and do not alias,
while stale/unregistered handles and slots return `None`. Construction rejects
duplicate slot IDs even for identical evidence, duplicate exact evidence
mappings across IDs, and conflicting revision mappings for one
`(SnapshotIdentity, module, signed path)` with differing digest/bytes. All are
deterministic naming both full origins/IDs independent of input order. The
exact-duplicate key includes digest and bytes; the conflict key is
`(SnapshotIdentity, module, signed path)` and returns distinct
`ConflictingRevision`; distinct snapshot/module/path identities with identical
bytes remain distinct A/B evidence. Existing fields are compared as exact
case-sensitive bytes with no normalization. The table exposes no authority,
transport, mutation or grant API.

## Non-module source registration

Non-module source records (entry text, prelude and scheme evidence) and their
deterministic canonical registration alongside snapshot module evidence are
specified in [source-registration.md](source-registration.md). They use a
distinct logical kind/key record shape and never alter the canonical
`source-evidence` schema 1 fields or golden vectors here.

## Future BuildIdentity boundary

A future `BuildIdentity`/artifact record must use its own domain separator and
separately versioned canonical schema, encode the atomic digest specification
identifier (no independently mutable digest-spec version), include evidence
schema version and exact source evidence records, never reuse
`glia.source-evidence\0`, and exclude local SourceIds, absolute host paths,
clocks and addresses. Remote verification must independently verify bytes and
recompute digests. Content identity never confers execution authority.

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

## Future BuildIdentity boundary

A future `BuildIdentity`/artifact record must use its own domain separator and
separately versioned canonical schema, encode the atomic digest specification
identifier (no independently mutable digest-spec version), include evidence
schema version and exact source evidence records, never reuse
`glia.source-evidence\0`, and exclude local SourceIds, absolute host paths,
clocks and addresses. Remote verification must independently verify bytes and
recompute digests. Content identity never confers execution authority.

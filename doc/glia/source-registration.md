# Glia non-module source registration (pure supporting contract)

This document specifies the pure `glia-library` D4 supporting contract for
registering non-module sources alongside verified snapshot module sources. It
does not implement frontend/session/IR migration, source delivery transport,
generation leases, `BuildIdentity`, production packaging, activation or ABI
changes.

## Immutable non-module source records

`NonModuleSource` owns immutable `Arc<[u8]>` source bytes and exact provenance:
`NonModuleKind`, exact key, `sha256-v1` digest over the exact bytes, and length.
Non-module kinds are exactly namespaced and ordered in canonical registration
order:

1. `Entry` — command/entry source text.
2. `Prelude` — operation-prelude source.
3. `OrdinaryBootstrap` — ordinary bootstrap scheme evidence.
4. `PinnedScheme` — pinned collection scheme evidence.
5. `CollectionScheme` — collection scheme evidence.

Keys are nonempty case-sensitive UTF-8 without ASCII control bytes (NUL,
newline, DEL and other controls reject), preserved without normalization.
`NonModuleSource::new` computes the digest from exact bytes;
`from_evidence` validates a caller-supplied digest, UTF-8 bytes and key before
retaining source bytes. A non-module record never claims snapshot membership or
a virtual snapshot module/signed path. Its `NonModuleOrigin` (`kind`, `key`,
`digest`, `length`) names it deterministically in diagnostics.

## Deterministic canonical registration and slots

`SourceRegistry::new(&ResolvedGraph, non_modules, SourceRegistrationLimits)`
builds one bounded immutable registration:

- Snapshot module evidence comes from the graph's dependency-first
  `ResolvedGraph::evidence_records` order (files in signed path order), with
  unchanged canonical `source-evidence` schema 1 records.
- Non-module sources follow in fixed kind order, sorted by exact case-sensitive
  key bytes, with digest/byte tie-breaks for deterministic duplicate/conflict
  diagnosis. Input order, transport framing and private table tokens never
  affect order.
- Slots are dense `0..len` in that canonical order. `SourceId` handles are
  opaque table-scoped private-token + dense-slot handles from the existing
  `SourceId` type; `id(slot)`, `get`, `get_slot`, `snapshot_record`,
  `non_module` and `iter` expose only validated views. Cloning a registry
  preserves token/handles; independent registries (and existing `SourceTable`
  values) have distinct tokens and reject foreign IDs as `None`. No slot is
  reused/remapped; A/B registries keep exact snapshot evidence identities and
  deterministic dense slots independently.
- Snapshot and non-module namespaces are distinct: a non-module key equal to a
  module name/path, or the same key in a different kind, is valid distinct
  evidence; keys differing only by case are distinct. Duplicate exact
  `(kind, key, digest, bytes)` rejects `DuplicateSource`; same `(kind, key)`
  with differing digest/bytes rejects `ConflictingSource`; both are
  deterministic and name both full `NonModuleOrigin`s.
- Retained records own their `Arc` bytes and survive dropping snapshots/graphs
  and original values. Cloning/retention confers no generation lease or
  authority. `SourceId`/tokens/registry IDs never enter canonical evidence
  (`source-evidence` schema 1 and its golden vectors are unchanged).

## Shared bounded validation and limits

`SourceRegistrationLimits` explicitly bounds record count (`max_records`),
per-record source bytes (`max_source_bytes`), aggregate source bytes
(`max_total_source_bytes`) and non-module key bytes (`max_key_bytes`). The
snapshot portion uses the corresponding `SourceTableLimits` through the bounded
projection API; non-module records share the same UTF-8/digest/exact-bytes
validation. Counts and snapshot byte totals are checked during bounded collection;
non-module per-record bytes, key bytes and checked aggregate prefix totals are
preflighted after canonical sorting so equivalent source sets return the same
first limit violation independent of insertion/transport order, before
registration output allocation. Non-module collection and registry records use
fallible `try_reserve`, reject early oversized size hints, sort in place with
`sort_unstable_by`, and return deterministic
`Projection`, `LimitExceeded`, `LengthOverflow` or `AllocationFailed` errors
without a partial registry. No stable-sort scratch allocation or source-byte
copying occurs in registration.

## Legacy compatibility and boundary

Existing `Snapshot`, `Module`, `ResolvedGraph`, `EvidenceRecord`,
`SourceTable`, `SourceTableLimits`, `ProjectionError`, source-evidence schema 1
and its golden vectors, resolver ordering and table-scoped `SourceId` behavior
are unchanged. New multi-source frontend/session APIs use this registry/source
record contract; legacy entry points keep opaque `Origin` semantics with
optional/non-resolving evidence lookup (`None` when unregistered). No loader,
transport, network, FHS, `Runtime`, `Executor`, grant or authority API is added,
and no runtime collection/ABI behavior changes.

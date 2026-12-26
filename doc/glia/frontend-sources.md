# Glia frontend multi-source consumption

`glia-frontend` consumes the canonical `glia-library` source-evidence,
non-module source-registration and `SourceRegistry` contracts defined in
[source-evidence.md](source-evidence.md) and
[source-registration.md](source-registration.md). The frontend does not encode
evidence, assign synthetic snapshot coordinates, resolve module graphs or
serialize `SourceId` handles. Each frontend source occurrence retains a
half-open span in its own source; sources are never concatenated or spliced.

## M1: Registered command sources

`analysis::analyze_registered` checks one command over a caller-supplied
`SourceRegistry`. `RegisteredAnalysis` selects the dense command slot, optional
operation-prelude slot and optional ordinary or pinned declaration origins.
Every source is consumed through the registry: command text is ranked as
non-module `Entry` evidence, prelude text as `Prelude`, ordinary/projection
declarations as `OrdinaryBootstrap`, pinned declarations as `PinnedScheme`,
and module files as snapshot evidence. `CollectionScheme` evidence remains
directly resolvable through the same registry views.

Validation order is deterministic:

1. Resolve required registry slots and roles (`InvalidHandle` for missing or
   wrong-kind registrations).
2. Resolve declaration origins through the registry and validate half-open
   in-bounds spans against their exact declaration spelling
   (`namespace::member`).
3. Parse the command and prelude source bytes using the same spans.
4. Check declarations and validate post-check binding/origin provenance
   (`InconsistentAnalysis` for mismatched provenance).

`Origin.source` is the registered dense `SourceId` slot in registered
analyses. Legacy entry points keep opaque revision origins and return `None`
for all new source-evidence lookups. Legacy mixed origins (for example command
revision 1, prelude revision 9 and declaration scheme origin 7) remain valid.

`Analysis` exposes exact source lookup without leaking registry tokens:

- `registered_source(&Origin)` returns the validated `RegisteredSource`
  snapshot record or non-module source for a registered slot and in-bounds span.
- `source_origin(&Origin)` returns the owned deterministic `SourceOrigin`
  summary: either an `EvidenceOrigin` snapshot identity or a `NonModuleOrigin`
  kind/key/digest/length.
- `source_evidence(&Origin)`, `evidence_origin(&Origin)` and `record(&Origin)`
  expose exact snapshot evidence. `non_module(&Origin)` exposes exact
  non-module evidence. `source_text(&Origin)` returns the exact slice for either.

`Checked` and `Session` expose the same lookup family for the retained registry
used by the current phrase.

## M2: Per-module checking and interface linking

`analysis::analyze_module` checks one library module over the shared
`SourceTable`. Each analysis owns an independent graph; no global cross-module
inference graph exists. A module selection currently requires one registered
source file per module; multi-file module analysis remains part of #1161.

`Analysis::module_exports` builds a bounded, ordered `ModuleExports`
observation. Exports retain their analysis-local `BindingId`, exact `Origin`
and `EvidenceOrigin`, declaration span, kind, visibility, initializer and
judgment. Discarded roots remain in the initializer list for purity checks.
Duplicate export names and post-check provenance mismatches return
`InconsistentAnalysis`.

`ModuleInterface::new` revalidates exports against producer source bytes,
canonical evidence, parsed declaration spans, names, kinds, exact binding
judgment and origins. Linking validates the interface snapshot identity, every module file and every
export origin and evidence against the consumer table before copying a scheme.
The scheme transfer copies types, effect rows and declaration equalities into
the consumer graph, sharing captured weak nodes and transitive shared equalities
once across exports of the same module; source and consumer graphs share no
inference handles. Transfer traversal is depth-limited and charged.
Built-in namespaces, duplicate module names and malformed interfaces reject
deterministically. Stale, foreign or mismatched evidence rejects with
`InconsistentAnalysis`.

`analysis::analyze_with_modules` checks every module in `ResolvedGraph`
dependency-first order. Direct dependencies link through validated
`ModuleInterface` values; independent modules remain independent. Every
non-entry module in the selected entry closure must have proved-empty
evaluation rows for all top-level initializers. Function and closure
construction with latent effects remains permitted because the initializer
evaluation row is empty. An effectful imported initializer fails with
`Failure::Unsupported` at its exact origin, source slot and binder span before
IR, specialization or emission. Entry-module roots keep their source order and
evaluation semantics; unused modules are checked and retain provenance without
initialization.

`analysis::analyze_registered_with_modules` provides the same validated linking
for a registered command entry. Ordinary and pinned declaration prefixes stay
separate from linked module imports; imports never extend those prefixes or
appear in `Analysis::bindings`.

## Retained shell sessions

`Session::with_snapshot` retains an owned immutable `Snapshot` and its module
dependency edges for all future phrases. Ordinary software upgrades do not
mutate this retained snapshot; a different snapshot uses a separate session.
`Session::prepare_source` registers each phrase as deterministic non-module
`Entry` evidence (monotonic zero-padded `shell/` key), builds a bounded
`SourceRegistry` through `glia-library`, and keeps published binding provenance
with its exact `SourceOrigin`. Snapshot evidence records and non-module keys
remain stable across phrases, so old bindings stay valid for new expressions
while their evidence is retained. Published lookups validate stored provenance
against the current registry and return `None` when evidence is stale, wrong
kind, foreign or absent. `Session::registered_source`, `source_origin`,
`source_evidence`, `evidence_origin` and `SourceRegistry` lookup also resolve
retained rejected-phrase evidence.

Retained evidence is provenance only. It confers no authority, grants no
capability and does not implement Host snapshot-retirement machinery.

## Resource accounting and non-goals

Observation construction, interface validation, scheme transfer and registered
session source-table growth charge work and use fallible reservations where
the frontend owns storage. Table limits and overflow return resource failures
distinct from invalid handles and source errors.

Checked IR `RootDescriptor`, `Plan::init` migration, module initialization
coordination, multi-file module checks, module/import syntax, collection
lowering, transport framing, authority and public ABI changes remain separate
work.

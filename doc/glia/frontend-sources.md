# Glia compiler source management and module resolution

`glia-frontend` owns one compiler-local source mechanism. It stores readable
source text, resolves `Origin` spans for diagnostics and links ordinary source
modules. It does not authenticate source bytes, serialize evidence, carry
release descriptors or signed inventory identities through checking.

## Source table

`source::SourceTable` maps dense local `u32` slots to immutable source text and
optional module metadata (`ModuleIdentity`: name, library-relative path and
slot). Slots are local identities; they are not derived from content and have
no authority meaning. Construction enforces explicit `SourceLimits` on entry
count, per-entry bytes and aggregate bytes. A missing slot, reversed or
out-of-bounds span, or non-UTF-8 boundary resolves to `None`.

`Module::new` validates module names with ASCII identifier rules and
library-relative paths with ordinary filesystem confinement (no leading `/`,
backslash, NUL, `.` or `..` segments). `FhsLibrary` reads only
`<root>/<Name>.glia` for a validated module name under the host-supplied
known-CID standard-library directory, conventionally `/ipfs/<dir-cid>`.
Standard-library directory identity is ordinary FHS content identity. A
standard-library overlay changes the effective directory and therefore the
selected source observed by compiler and shell using the same effective FHS.

## Ordinary module resolution

`source::resolve_modules` scans supplied root sources for qualified references
and loads only referenced source modules transitively. A loader returning
`None` means no source module has that name; the checker then resolves a
compiler primitive or reports an unresolved name. The resolver reports cycles,
missing named entry modules and loader identity mismatches, and orders the
resolved closure dependency-first. `ModuleGraph` records modules and direct
dependencies; it never enumerates or validates an entire library directory.
Whole-library validation belongs in CI.

`resolve_module` loads one named entry module and its transitive dependencies.
The checker's qualified-name resolution checks linked source modules first. A
source module owns its namespace: a missing member does not fall back to a
compiler implementation with a familiar spelling. Source modules named `Pair`,
`Byte`, `Option`, `List` and `Map` are ordinary modules. Compiler primitives
remain selected by their resolved declaration identities and origins when no
source module exists.

## Module checking and interfaces

Each module analysis owns an independent inference graph over the shared
`SourceTable`. `ModuleExports` records validated spans, origins, export kinds
and initializer judgments. `ModuleInterface::new` copies that bounded
observation into an explicit interface. `analyze_with_modules` and
`analyze_sources_with_graph` check the resolved transitive closure in
dependency-first order and link every direct dependency through a validated
interface. Imported top-level initializers must have proved-empty evaluation
rows; function values may retain latent effects. Duplicate export names,
foreign or absent source slots and provenance mismatches reject
deterministically.

Analysis source access is limited to ordinary lookup: `source_text(&Origin)`
returns the exact span and `source_ref(&Origin)` returns text with optional
module metadata. Legacy entry points keep caller-supplied opaque revision
origins and no source table.

Current visibility is public-for-every-top-level-declaration and module
analysis is one file per module. Multi-file modules and explicit `pub`
visibility remain ordinary module work without placeholder policy in this
source contract.

## Shell source retention

The production shell uses the legacy frontend session checker. Shell `Store`
retains source text only for live published definitions, which are needed for
later diagnostics, closures and aliases. Expressions, failed initializers,
unpublished cancellations and other non-live submissions release provisional
source when the submission ends. The current submission supplies its own
source for rendering. Shell recall history is a separate editor policy.

## Current integration boundaries

Command IR lowering does not yet lower calls to linked source-module exports,
and scalar shell evaluation does not yet admit qualified imported calls. Both
report their existing unsupported/inconsistent diagnostics. The FHS directory
delivery, source loader, transitive resolver, source table and validated
module interfaces are ready for those separate lowering owners.

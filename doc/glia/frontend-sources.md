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
count, per-entry bytes and aggregate bytes for ordinary and module entries;
module metadata counts toward those limits. The command entry keeps an
independent `SOURCE_BYTES` allowance and embedded bootstrap entries are exempt,
so valid command input is not reduced by modules or bootstrap overhead. A
missing slot, reversed or out-of-bounds span, or non-UTF-8 boundary resolves to
`None`. Filesystem-backed module loaders receive the remaining text allowance
and read at most one byte beyond it before allocating or copying source text.

`Module::new` validates module names with ASCII identifier rules and
library-relative paths with ordinary filesystem confinement (no leading `/`,
backslash, NUL, `.` or `..` segments). `FhsLibrary` reads only
`<root>/<Name>.glia` for a validated module name under the host-supplied
known-CID standard-library directory, conventionally `/ipfs/<dir-cid>`.
`FhsLibrary::module_names` uses `std::fs::read_dir` and returns the sorted
names of regular files with valid module names and the `.glia` suffix.
Directory errors fail the whole listing. Listing does not parse source files.

### FHS path and authority

The Host resolves `lib/glia/stdlib` from the effective composed FHS root with
the existing `select_executable` UnixFS selector in
`Installed::standard_library_directory`. Missing paths yield `None`; a file
at the path or an unavailable or malformed directory fails the selection. The
effective root is the epoch root after replacement and whiteout composition,
so a replacement changes the directory CID and a whiteout can remove it.
The stock `fhs-sources.json` stages the real Glia tools at `bin/glia/` and
ordinary `.glia` sources at `lib/glia/stdlib/`. Ordinary FHS path validation
keeps exact case and rejects case-insensitive collisions, so source module
names such as `Base.glia` remain portable across installations.

An ordinary Cell has a private empty root. Existing `fs_intercept` maps only
`/ipfs/<cid>/...` to read-only `PinsetCache` reads; there is no existing
ordinary-Cell API that mounts an FHS subtree at `/lib/glia/stdlib`. `CidTree`
is attached only by `Builder::kernel`. The Host therefore passes the effective
directory CID as `WW_GLIA_STDLIB=/ipfs/<dir-cid>`. The compiler and shell
spawn wrappers reject caller-supplied environment; the Host sets this value
from the verified generation. Passing the effective root CID instead would
expose the whole FHS rather than the library subtree. The Host verifies
directory selection. The shared cache materializes subpaths through its
configured pinner. The Host's `RetainedPinner` reads them with
`cell::image::read_verified_path`, which verifies UnixFS directory and file
blocks and reports an absent edge as `CompositionError::MissingPath`. The
generic `HttpClient` pinner adapter delegates to Kubo `cat` without that
per-file verification. A verified missing UnixFS edge maps to ordinary
`NoEntry`; unavailable blocks, malformed data and cancellation remain distinct
errors. No post-materialization path probe reclassifies unexpected absence as
`NoEntry`. `FhsLibrary::from_env` accepts only an
`/ipfs/<alphanumeric-cid>` root.

For read-only directory opens, `CacheMode::list_directory_in` calls the
configured pinner under the existing filesystem transaction and cancellation
scope. Pinners reject listing by default. `RetainedPinner` delegates to
`cell::image::read_verified_directory`, which uses the Composer path walk,
checks the selected UnixFS directory and classifies immediate links. Raw
file contents remain opaque until opened. Cell retains the listing on the
directory descriptor. WASI libc obtains each entry's metadata hash from
the verified name and immutable path. Relative opens stay under the same CID.
The route requires the existing cache and rejects writes and parent traversal.
It adds no grants, authentication, separate inventory or Glia path rules.

`/version` exposes `kernel_effective_root`. Developers can inspect the
effective directory CID with the local Kubo node, for example
`ipfs dag resolve /ipfs/<kernel_effective_root>/lib/glia/stdlib`.

### Bootstrap declarations and missing libraries

`byte_prelude.rs` contains provider operation declarations
`IO::read_byte`, `IO::write_byte` and `IO::write_string`, plus ordinary
bootstrap declarations `Byte::of_i32`, `Byte::to_i32` and `Option::fold`.
`Byte`/`Option` representation conversions and I/O operations are genuine
first-command primitives. `Option::fold` remains a temporary bootstrap
requirement until source-module lowering and shell evaluation can execute a
library-supplied implementation under an explicit first-command profile
revision. Pinned collection declarations (`List::map`, `List::fold`, `Map::get`,
`Map::update`) and pair projections are checker/IR representation primitives
selected explicitly by callers, not command-prelude fallbacks. No embedded
ordinary source-module implementation exists.

When the effective FHS has no standard-library directory, the Host supplies no
`WW_GLIA_STDLIB` and the frontend uses only these bootstrap declarations for
older-generation compatibility. An absent module file returns `None` from the
loader and can resolve only a bootstrap primitive or report an unsupported
name; it never supplies an embedded module implementation. Malformed or
unreadable module files fail compilation with a source diagnostic. A source
module that exists owns its namespace, so a missing member does not revive a
bootstrap declaration with the same spelling. The legacy bootstrap path can
retire once supported generations always carry the standard-library directory
and the first-command bootstrap contract is revised.

## Ordinary module resolution

`source::resolve_modules` scans supplied root sources for qualified references
and loads only referenced source modules transitively. A loader returning
`None` means no source module has that name; the checker then resolves a
compiler primitive or reports an unresolved name. The resolver reports cycles,
missing named entry modules and loader identity mismatches, and orders the
resolved closure dependency-first. `ModuleGraph` records modules and direct
dependencies, is bound to the source-table identity and generation, and never
enumerates or validates an entire library directory. Foreign or stale graphs
and unknown command roots reject before analysis rather than silently linking
nothing. Whole-library validation belongs in CI.

`resolve_module` loads one named entry module and its transitive dependencies.
The checker's qualified-name resolution checks linked source modules first. A
source module owns its namespace: a missing member does not fall back to a
compiler implementation with a familiar spelling. Source modules named `Pair`,
`Byte`, `Option`, `List` and `Map` are ordinary modules. Compiler primitives
remain selected by their resolved declaration identities and origins when no
source module exists.

## Shared module lookup

Shell evaluation and completion can use `glia_frontend::lookup`.
`FhsLibrary::module_exports(name, work)` resolves the module and its dependencies
with `resolve_module`. It calls `analyze_with_modules_with_contracts` with
the command compiler's operation contracts, ordinary declarations and
`MODULE_LIMITS`. It returns every checked public export in source order as
`VisibleExport { name, kind, arity }` in
`CheckedModuleExports { module, exports }`: public values, functions and
aliases; public type names, including opaque types; and constructors of
non-opaque public types. Private types and opaque constructors stay hidden.
Lookup neither runs initializers nor changes session state. Callers must filter
by prefix before applying response limits to either list.

`ModuleLookupError::Resolve` preserves resolver diagnostics.
`ModuleLookupError::Check` retains the checker failure and its `SourceTable`
for path and span lookup. `is_incomplete()` identifies source, parser and
checker resource limits, and provider I/O or grant failures that may hide
source. Syntax errors, missing modules, cycles and language errors remain
definitive.

### Installed directory test

Use the repository's P3 toolchain and Kubo 0.33.0. The signed test frontend
reports the Host-supplied path, names, replacement export and masked file
availability. It also checks that command resolution retains the effective
producer and excludes the masked module. It stops compilation after the
observation.
The test compares each directory CID with the running Host's effective root.

```sh
make kernel status p3-welcome discovery-cell glia-source-policy glia-stage-fixtures glia-stdlib-probe
WW_TEST_REQUIRE_KUBO=1 \
WW_GLIA_SHELL_SHA256=$(shasum -a 256 target/glia/shell.wasm | cut -d' ' -f1) \
WW_GLIA_SOURCE_POLICY_SHA256=$(shasum -a 256 target/glia/source-policy.wasm | cut -d' ' -f1) \
cargo test --locked --config 'profile.test.package."blake3".opt-level=3' \
  --config 'profile.test.package."sha2:0.10".opt-level=3' \
  -p ww --test cli_image_update -- --ignored --exact --nocapture --test-threads=1 \
  glia_stdlib_directory::installed_effective_stdlib_directory_enumerates_overlays_and_whiteouts
```

The stock production-path rehearsal uses `make -j1 glia-production-package`.
It builds the release Host with the matching signed opt-in source-policy
(`target/glia/source-policy.wasm`) and shell (`target/glia/shell.wasm`)
digests and qualifies installation, compilation of imported library modules,
execution without source modules, shell startup, denial, upgrades, recovery,
rollback and artifact substitution refusal. See
[development-package.md](../../tests/glia/development-package.md).

## Module checking and interfaces

Each module analysis owns an independent inference graph over the shared
`SourceTable`. `ModuleExports` records validated spans, origins, export kinds
and initializer judgments. `ModuleInterface::new` copies that bounded
observation into an explicit interface. `analyze_with_modules` and
`analyze_sources_with_graph` check the resolved transitive closure in
dependency-first order and link every direct dependency through a validated
interface. Imported top-level initializers must have proved-empty evaluation
rows; function values may retain latent effects. Duplicate export names
report `DuplicateBinder` at the second binder and are checked for entry modules
as well as requested exports. Foreign or absent source slots, interfaces from a
different source table and provenance mismatches reject deterministically.
Unresolved monomorphic exports (shared weak types or unresolved shared latent
effect rows not generalized by the declaring module) are rejected at interface
construction because independent consumer graphs cannot preserve their shared
constraints. Export-boundary traversal visits each resolved type and row node
once with bounded charged scratch.

Analysis source access is limited to ordinary lookup: `source_text(&Origin)`
returns the exact span and `source_ref(&Origin)` returns text with optional
module metadata. Legacy entry points keep caller-supplied opaque revision
origins and no source table.

The frontend checks one file per ordinary module. Declarations are private
by default. A module can call its own `let step x = x + 1` from
`pub let twice x = step (step x)`. Clients can use `Math::twice` when the
module is named `Math`. They cannot use `Math::step`. The checker retains
every initializer in source order and checks imported modules for effects,
including effects in private declarations.

`pub type` exposes the type and its constructors. `pub type opaque` exposes
the type alone. `pub type opaque(eq)` additionally exposes the
[derived equality and key requirements](source-analysis.md#branching).
A public value or function cannot expose a private type in
its inferred signature. Compiler-supplied bootstrap declarations have no
ordinary module source. The checker uses their selected identities only
when no source module owns the namespace.

## Checked imports

`analyze_sources_with_graph_with_contracts` and its contract-free wrapper
retain the selected command's checked producers. `Analysis::dependencies()`
borrows each producer once in dependency-first order. A diamond shares its
common producer. If the graph has multiple command roots, each result
excludes initializers unique to other roots. Traverse `definitions()` in
source order, including discard binders. Use `ModuleInterface` for visibility.
The producer retains all bodies and initializer judgments.

Call `root.resolve_import(consumer, binding, work)` with the analysis that
issued the binding. For a direct command import, use the command as both
root and consumer. A hit returns `ResolvedImport { analysis, binding }`
for the immediate exported binding, including aliases. Follow subsequent
edges with the same root. The consumer owns the reference instance, type
and effect occurrence. The producer owns its definition, graph and source
origins. Keep each ID with its owner.

A valid local binding returns `Ok(None)`. Foreign consumers, stale handles
and links without a retained producer return `Failure::InvalidHandle`.
Interface-only analysis does not retain providers. Hits and misses charge
the caller's work allowance.

For shell admission, `lookup::library_sources()` pairs a fresh source table
with the same prelude used by export lookup. Call `source::resolve_phrase`
with the parsed submission and the ordinary library loader. Pass the table,
resolved phrase, `prelude.config(revision)` and `prelude.contracts()` to
`Session::prepare_with_imports`. Use a fresh increasing revision on retry.
`Checked::dependencies`, `resolve_import` and `resolve_dependency` borrow
the checked closure only during admission. The caller must own any plan
needed after admission. The frontend does not execute initializers.

All producer definitions pass the existing interface and purity checks.
Only referenced export schemes enter the session graph. Imported bindings
do not enter the session directory or shift recursive publication targets.

### Module generations in a session

Use `ModuleIdentity::slot()` to resolve diagnostics in the current source
table. Use `ModuleIdentity::generation()` on each checked dependency for
persistent ownership. A module type ID includes its generation and declaration
ordinal. Command analyses keep source-table ownership. Session admissions
reuse a committed generation when the module name, canonical library path,
exact source bytes and ordered direct dependency generations match. Resolution
and visibility checks still run for every phrase.

A change to a transitive dependency creates new generations for its users.
An unrelated file or a change to the directory CID alone has no effect.
Even a whitespace edit creates a distinct generation. Restoring the exact
closure recovers the original generation. Two sessions never share owners.
To identify a definition across analyses, pair its generation with its
position in `Analysis::definitions()`, counting private definitions, aliases,
discards and each recursive group member. Resolve each `BindingId` in its
own analysis. A definition can have multiple specializations.

The session reserves storage before admission. Generations and imported
declaration groups commit with graph refinements at `begin_evaluation`.
Dropping preparation discards provisional entries and retires their IDs.
Dropping evaluation keeps committed owners and refinements without publishing
new bindings. Comparisons use `public_equality`. Retaining declarations
does not make their constructors visible.

A separate lifetime allowance uses `MODULE_LIMITS` for generation count
and aggregate source bytes, including names and paths (64 generations,
256 KiB). Direct edges connect distinct earlier generations, so at most
2,016 edges can be retained. Comparisons consume submission work. At capacity
a new generation fails with `SchemeLimit`. Existing generations remain
available until teardown. The caller budgets runtime state separately.

`ImportRejected::Module` uses the supplied source table.
`ImportRejected::Submission` uses session revisions. Copied evidence uses
the first qualified reference to each member. Shared constraints without
a unique site use the first requested export in declaration order.
Keep the submission source while reachable schemes reference its revision.

## Shell source retention

The production shell uses the legacy frontend session checker. Shell `Store`
retains source text only for live published definitions, which are needed for
later diagnostics, closures and aliases. Expressions, failed initializers,
unpublished cancellations and other non-live submissions release provisional
source when the submission ends. The current submission supplies its own
source for rendering. Shell recall history is a separate editor policy.

## Current integration boundaries

Command lowering and scalar shell evaluation consume checked source-module
imports through their ordinary paths. Shell completion uses the shared
read-only lookup independently. It matches a prefix across the complete list
before applying candidate or byte limits. A truncated singleton requires
explicit acceptance. Completing a qualified member replaces only the member
token and leaves the rest of the draft editable. The Cell and native editor
share `newline_with_indent` for automatic continuation indentation, including
after incomplete input.

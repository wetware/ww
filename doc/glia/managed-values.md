# Shared managed-value lowering and qualification

The command compiler lowers every checked source through one shared typed
pipeline: a consolidated checked IR in
[`ir/build.rs`](../../glia/frontend/src/ir/build.rs), a program-local ground
type table in [`ir/value.rs`](../../glia/frontend/src/ir/value.rs), one
specialization planner in [`ir/specialize.rs`](../../glia/frontend/src/ir/specialize.rs)
and its included implementation modules, and one type-directed emitter in
[`ir/command.rs`](../../glia/frontend/src/ir/command.rs) and
[`ir/command_emit.rs`](../../glia/frontend/src/ir/command_emit.rs). There is no
whole-program `requires_gc` router and no independent GC semantic compiler.
Scalar, byte, string and managed forms in the same source share one plan,
evaluation order, failure propagation and set of resource limits. Pipes,
effectful named helpers and top-level or lexical captures are no longer tied
to one representation path.

This is a private output representation, not a public IR extension, a
production profile selection, an engine/configuration change, a
collection-profile commitment or an authority/ABI change. Runtime GC
governance and production map lowering remain separate workstreams.

## Representation and supported forms

The private emitter emits one core module exporting `glia_main_v2 () -> i32`,
using type-directed layouts selected from compact program-local `TypeId`s:

- Scalar `unit`, `i32`, `bool`, `Byte` and `Option Byte` stay unboxed.
  `Option Byte` uses the i32 sentinel representation (`256` is `None`),
  including `Byte::of_i32`, `Byte::to_i32`, `Option::fold` and
  `IO::read_byte`/`IO::write_byte` paths.
- Strings are unboxed `(offset, length)` i32 ranges over the module's
  immutable linear data segment. They are not WasmGC structs. Pure string
  calls and discarded literals need no memory import or data segment; memory
  and data are emitted when read/write operations or string equality make
  them observable.
- Ground `Option T`, `Pair`, and immutable `List T` values use private
  nullable WasmGC structs inside one recursive type group. `Option Byte`
  remains unboxed rather than using a managed option. List tails share cons
  references; spread tails preserve identity. Patterns extract matching
  fields once and select the first matching arm.
- A tuple with three or more fields uses a private WasmGC array. Each
  position holds one logical field, including unit. The compiler evaluates
  fields in source order before it fills the array from the operand stack.
  The array becomes visible only after initialization. A nominal variant
  stores its constructor ordinal and at most one payload. The planner
  distinguishes nominal applications by declaration identity and ordered
  arguments. A pattern tests the tag before projecting a refutable payload.
  The emitter retains the original layouts for pairs, options and lists.
- Named functions, local functions and literal/referenced callbacks compile
  to shared private Wasm function bodies keyed by origin, concrete
  parameter/result representations and lexical parent. Captures are hidden
  parameters propagated transitively from the wrapper or top-level roots to
  their callers; a local function's body stays distinct for different lexical
  parent specializations. Pure polymorphic empty-list and `None` definitions
  compile to specialized zero-parameter bodies at each ground use. Literal
  callbacks, including `Option::fold` and pipe callbacks, are bodies rather
  than inlined regions.
- Closed targets for `List::map` and `List::fold` remain required: captured
  collection callbacks, function values, computed targets and partial
  collection applications remain `Unsupported` at their source spans.
  `Option::fold` and named pipe stages can carry captures. Map literals,
  pinned `Map::get`/`Map::update`, non-ground runtime values and
  function-valued products remain deferred or `Unsupported` at their source
  spans.

## Operations, primitives and provenance

`perform` is lowered only when the resolved operation declaration carries an
explicit caller-selected `OperationDeclaration` contract in `Prelude`. The
contract's revision, exact declaration name span, kind and signature/effect
row are validated when the analysis is built; the shared IR builder looks up
the contract by the exact `OperationId` and rejects a missing contract as
`Unsupported` at the perform site. No hardcoded prelude source text, spelling
or signature-only matching grants a primitive. Ordinary bootstrap primitives
(`Byte::of_i32`, `Byte::to_i32`, `Option::fold` and projections) are likewise
recognized by resolved binding identity; direct calls and used alias chains
(local or top-level, ordinary or user-defined) are callable, while standalone
references or unused aliases are rejected by the IR builder with their
original spans. Alias resolution uses one charged rule bounded by the
declaration count; malformed cycles are rejected as `InconsistentAnalysis`.

## Evaluation, failure and resources

Source-order evaluation and exact failure propagation are preserved across
representations. Calls and constructors evaluate arguments left to right,
callbacks run at most once per visited element, and failure returns the
command status without replaying a failed write or running later actions.
Function bodies mark whether they can fail; fallible calls check the shared
failure flag and early-return defaults. GC references live in wasm locals and
parameters across host `write`/`read` imports, including forced collections
in the qualification harness.

The plan applies body, pending, operation, call and storage limits; pending
counts queued bodies and scheduled tasks, task buffers are charged before
allocation, and capture/failure propagation plus repeated scans are charged
worklists over indexed edges. The emitter applies function, local, operation,
scratch and output limits. Scratch accounts for live machine locals, binding
and temporary entries, operand stack entries, control frames and pattern work;
final WAT text, data and temporary output use their separate stage output
limit. Work is charged for plan actions, graph observations, repeated scans,
emitted text/data and allocation growth; failed attempts publish no text and
exact retries reproduce the same WAT. IR pattern building, type unification,
pattern planning and pattern emission use bounded explicit work stacks, so
deep checked patterns and nested constructors do not consume native recursion
depth. Small-stack checks are native debug observations, not a release Wasm
limit, and no tested valid program is newly rejected. A read-capable command
emits one cursor reset at wrapper entry before initializers, so a reused
instance starts fresh while initializers and the entry body share that
invocation's cursor.

## Qualification coverage

Run the focused frontend checks with:

```sh
cargo test --locked --offline -p glia-frontend --lib ir::tests
cargo test --locked --offline -p ww --test glia_stage compiler::
cargo test --locked --offline -p glia-frontend
```

`ir::tests` covers shared specialized bodies, capture propagation, closed
collection callback rejection, mixed layout selection, operation-contract
validation, independent exact/one-below planner and emitter limits for nested
branches, wide lists and transitive captures, unused declaration cost
stability, the stage output ceiling, malformed plans and control/pattern/pipe
markers, scoped aliases and cycle rejection, all work cutoffs,
allocation-failure retry sweeps, deterministic WAT and small-stack deep
lowering/emission. `tests/glia/compiler.rs` executes scalar, byte, string, list,
pair, Option, collection, callback, capture, control-order, failure-prefix,
read-cursor reuse (including initializer reads) and forced-GC programs with
Wasmtime.

Generated-core and production-component qualification lives in
[`tests/glia/emission/managed.rs`](../../tests/glia/emission/managed.rs) and
runs with the existing Glia stage suite (`make test-glia-stage` after building
the pinned fixtures). It covers:

- source and WAT component builds through the production driver and assembler,
  ABI v2 import validation, deterministic WAT across planners/revisions, and
  execution through the production runtime Cell for pairs, Option, matches,
  destructuring, strings, byte I/O, lists, structural sharing and saturated
  `List::map`/`List::fold`;
- forced moving GC on the canonical pinned engine during host write imports
  while list and pair roots are live, retained roots across multiple
  collections, exact write/read failure propagation and retry in the same
  Store, and sustained replacement across a fold that GC-collects each
  iteration with bounded heap capacity;
- callback construction effects and evaluation order for `List::map`,
  `List::fold` and `Option::fold`, including empty lists, nested callbacks,
  conditional steps and failure prefixes, plus polymorphic helpers specialized
  at multiple ground Option, pair and list types, pair projections, Option Byte
  fallback and absent-Option callback construction;
- callback failure injection at every write attempt and cancellation during a
  blocked write, checking exact prefixes and no callback replay;
- P3 component read suspension, resume and Store-drop cancellation while
  managed list roots and suspended `List::map`/`List::fold` callbacks are live
  without callback replay, plus direct core async host suspension with three forced
  collections before resume and core call-future cancellation;
- fuel exhaustion (`Trap::OutOfFuel`), Store reuse after replacing fuel, and
  allocation-failure trapping under a test-only `StoreLimits` GC-heap cap;
- the existing executable emission controls in the same suite for scalar,
  byte, string, branch, short-circuit and pipe paths.

Canonical engine configuration remains unchanged: `StoreLimits` is a
test-harness limit for failure mapping, not a production GC cap. Empirical
feasibility evidence established that collector scanning and bulk copies are
not proportional to current fuel accounting and that the copying collector
keeps a fixed 4 GiB virtual reservation; runtime-wide caps and cost modeling
remain separate resource-governance work.

## Cancellation finding (pinned Wasmtime 48)

Dropping a `Store::run_concurrent` future drops only the host-side call
handle. It does **not** cancel the suspended guest task or release that
task's GC roots: after dropping the future, the concurrent state table still
contains the guest task and an explicit `Store::gc(None)` still observes the
suspended roots. The task is torn down safely when the owning `Store` is
dropped. Production Cell teardown drops the Store, so teardown cancellation
is safe; resource-governance code must not assume future drop terminates
guest work.

The tracked minimal reproducer is
`run_concurrent_cancellation_reproducer` in
[`tests/glia/emission/managed.rs`](../../tests/glia/emission/managed.rs): an
async export allocates a GC struct and loops on `thread.yield`; after polling
`run_concurrent` briefly, dropping the future leaves
`concurrent_state_table_size()` above baseline, while `Store::gc(None)` and
Store teardown remain valid. In contrast, dropping a raw core `call_async`
future cancels that activation and releases its roots for collection; the
managed test covers both paths separately.

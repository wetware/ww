# Private managed-value lowering and qualification

The command emitter lowers checked sources that contain managed-value forms
through a private WasmGC backend in
[`command/gc.rs`](../../glia/frontend/src/ir/command/gc.rs). The routing test
is `gc::requires_gc`; programs without pair, Option, match, destructuring,
list or collected-call expressions continue through the existing scalar/byte
specializer and emitter unchanged. This is an internal output lowering, not a
public IR extension, a production profile selection, an engine/configuration
change, a collection-profile commitment or an authority/ABI change.

## Representation and supported forms

The private backend emits one core module exporting `glia_main_v2 () -> i32`,
using one recursive group of private WasmGC struct types:

- Ground `Option T` values use nullable `(ref null $option)` struct references.
  `Option Byte` keeps the existing unboxed `i32` sentinel representation
  (`256` is `None`), including `Byte::of_i32`, `Byte::to_i32`, `Option::fold`
  and `IO::read_byte`/`IO::write_byte` paths.
- Immutable `List T` values use nullable self-recursive cons struct references.
  Spread tails share the tail reference. Element order and pattern matching
  follow source order; empty lists are null cons references.
- Ground pairs use nullable structs; unit fields are omitted. Pair projections,
  nested local destructuring and exhaustive match arms select the first
  matching arm once.
- Strings are immutable `(offset, length)` structs over the module's linear
  data segment. I/O uses the ABI v2 `read`/`write` imports and the existing
  linear staging ranges; pure string comparison uses a local memory with no
  I/O import.
- Closed function definitions and closed literal/referenced callbacks on
  saturated `List::map` and `List::fold` are inlined. Calls preserve
  left-to-right evaluation, invoke each callback at most once per visited
  element, stop immediately on an escaping failure and never replay a failed
  write. Callback construction arguments for `List::map`, `List::fold` and
  `Option::fold` are evaluated once left-to-right before the seed/list/option
  arguments. Leading discarded `let` forms may carry construction effects
  before a closed literal or referenced callback; empty lists still evaluate
  construction effects but invoke the callback zero times, and a construction
  failure stops later arguments. Pinned collection callback classification
  remains checker-owned: captured `List::map`/`List::fold` targets, function
  values, computed targets and partial collection applications remain
  `Unsupported` at their source spans. `Option::fold` and directly applied
  function literals are inlined against their lexical environment; they do
  not escape as function values.
- Polymorphic empty-list and `None` definitions that are pure are specialized
  at each ground use. Non-ground runtime values, map literals, pinned
  `Map::get`/`Map::update`, and pipes containing managed forms remain
  `Unsupported`; map lowering remains deferred under the separate CHAMP and
  bounded-collision workstream.

Source-order evaluation and exact failure propagation are preserved. The
legacy `OptionByte` path and its WAT remain selected when no managed form is
present. The private backend validates selected IO operation names,
signatures and declared effects before emitting ABI v2 calls. It applies the
existing work, operation, local, scratch, function and output limits plus the
specialization body, pending/nesting, operation, call and storage limits.
Storage accounting covers output/body/data growth, definitions, polymorphic
specializations, types, locals, temporaries and cloned environments; string
data growth is work-charged and bounded before allocation. Failed attempts
publish no text and exact work retries reproduce the same WAT.

## Qualification coverage

Run the focused frontend checks with:

```sh
cargo test -p glia-frontend --offline --lib ir::command::gc::tests
cargo test -p glia-frontend --offline
```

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
  fallback in the GC path, and absent-Option callback construction;
- callback failure injection at every write attempt and cancellation during a
  blocked write, checking exact prefixes and no callback replay;
- P3 component read suspension, resume and Store-drop cancellation while
  managed list roots and suspended `List::map`/`List::fold` callbacks are live
  without callback replay, plus direct core async host suspension with three forced
  collections before resume and core call-future cancellation;
- fuel exhaustion (`Trap::OutOfFuel`), Store reuse after replacing fuel, and
  allocation-failure trapping under a test-only `StoreLimits` GC-heap cap;
- the existing executable emission controls in the same suite, which continue
  to pass unchanged for the scalar, byte and string paths.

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

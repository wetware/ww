# Source judgments (2d.1 through 2d.3)

[`analysis::analyze`](../../glia/frontend/src/analysis.rs) checks one
command file. Pass UTF-8 source, a caller-owned revision number and a
mutable work allowance. Parsing uses the existing [arena and input
limits](parser.md). The [checker](../../glia/frontend/src/analysis/check.rs)
uses one graph transaction with [guarded planning](schemes.md#guarded-planning).
Use `analyze_with_planning` and `Planning::Full` for the same source
and replay policy with full capture discovery.

The checker accepts sequential definitions, local bindings, discards,
unqualified names, unit, signed i32 literals, grouping, function literals,
grouped parameters, staged calls and operations from a selected prelude.
It checks every initializer, including unused ones.

The command entry is `let main () = ...` with unit result. Multiple entry
definitions are outside this slice. Unsupported constructs such as
qualified ordinary names, `!pure`, pairs and arithmetic return
`Failure::Unsupported`. The checker retains
parser diagnostics and distinguishes unknown names, invalid entry points,
non-callable values, type errors and exhausted resources. A limit gives
no language verdict.

## Reusing the result

- `Analysis` borrows the exact source and owns its parsed file. The
  committed graph is available only through a shared reference. No new
  transaction or inference pass is needed to inspect types or effects.
  `Graph::resolve` and `Graph::inspect` validate handles and charge the
  reader's allowance. Inspecting a row exposes its expression. An unknown
  stays flexible subject to the retained equalities.
- `Analysis::definitions` pairs top-level syntax and bindings in source
  order. `Analysis::fact` indexes facts by expression occurrence and checks
  arena identity. A local let records the introduced binding. Use
  `Analysis::parameters` for a function binding and `Analysis::literal_parameters`
  for a literal expression. Both return parameter types and binding IDs
  in source order. Unit patterns have no ID. Read each
  binding's judgment, scheme correspondence and use sites through the
  existing graph APIs. IDs from another analysis fail even at the same
  revision and byte offsets.
- Each expression records its lexical scope, type and immediate effect.
  Scope links walk visible `BindingId` values from nearest to oldest.
  An initializer sees the previous scope. Its binder becomes visible
  after checking and a discard never enters lookup. A reference records
  the particular `InstanceId`. Groups preserve that occurrence.
- A function declaration starts before the checker allocates its parameters.
  Each parameter has one monotype. Later parameters shadow earlier ones.
  The checker builds arrows from right to left. Only the innermost arrow
  receives the body effect. Constructing the function and supplying fewer
  than all grouped parameters invoke no body effects.
- Explicit definitions and direct function literals, including parenthesized
  literals, generalize through the existing [scheme rules](schemes.md).
  Direct aliases inherit their target's scheme. A computed value such as
  `keep ()` remains monomorphic even when construction is pure.
  `let id x = keep () x` generalizes the eligible argument type.

## Staged calls

`Analysis::stages(expr)` replaces the single `Fact.application` field.
It pairs each argument occurrence with its `Application` in source order.
Each record retains both input judgments, the invoked latent row, the
cumulative result judgment, the ordered join operand and the source span
from the callee through that argument. The final result is the expression
judgment. The checker evaluates the callee first. It checks and applies one
argument before scheduling the next. Failed stages stop the traversal.

The parser gives each argument its own expression occurrence. Its fact
indexes one entry in the analysis-owned stage table. This keeps the
association unambiguous when evaluating an argument appends nested stages.
A lookup checks arena ownership. Walking a call takes linear time in its
argument count. The checker keeps one pending application per active call.

For a named call, the checker uses the resolved arrow to check the argument
and obtain the result type. It reads the instance's own node for
[call provenance](schemes.md#logical-joins-and-physical-rows-2c4).
If that node stores an arrow, the application fact and the final join
retain its latent handle. The join records `JoinSource::Call` even if a
different arrow won a merge. Unification equates the two latent rows.
If the instance node still stores a variable, only its representative
has an arrow. The checker uses the resolved row without a call link.
Subsequent stages consume the preceding result and its join operand.
They do not reuse the initial reference's call identity.

In [the higher-order fixture](../../glia/frontend/tests/fixtures/apply.glia),
`apply` has type `∀a b ε. (a →{ε} b) →{} a →{ε} b`. The literal bound to
`id` has type `∀a. a →{} a`. The two references to each function instantiate
independently. The graph retains two fresh callback rows. Unifying each
callback with its corresponding `id` equates its row to the empty row.

| Expression | Result type | Cumulative effects |
|---|---|---|
| First `apply id` | `i32 →{ε₁} i32` | ∅ |
| `apply id 42` | `i32` | ε₁ = ∅ |
| Second `apply id` | `unit →{ε₂} unit` | ∅ |
| `apply id ()` | `unit` | ε₂ = ∅ |

The body of `main` joins both constrained rows. Its type is
`unit →{} unit` modulo those equalities. Inspecting the stored row
expression alone need not yield a fixed empty row.

## Selected operations and `perform` (2d.3)

Pass a [`Prelude`](../../glia/frontend/src/analysis/operations.rs) with
its own source and revision to `analyze_with_prelude`. Use
`analyze_with_prelude_and_planning` to select the planner explicitly.
Use distinct revision numbers to disambiguate diagnostics. The checker
parses the command and prelude separately with `parse_file` and
`parse_prelude`. Each input has its own parser limits. Both contribute
to memory use while live. The caller selects declarations independently
of runtime implementations, permissions and capabilities.

The checker accepts `unit`, `i32`, `Byte` and one level of `Option` over
those types. It rejects duplicate operation names at the second declaration
with `Failure::DuplicateOperation`. An unsupported type reports
`Failure::Unsupported` in the prelude, even for an unused declaration.
All name comparisons use the optional module and the member separately.
An ordinary function cannot satisfy an operation lookup. With a selected
prelude, even an empty one, an unknown operation reports
`Failure::Unresolved` at its name. Without a selected prelude the existing
entry points continue to report `Failure::Unsupported` for `perform`.

1. Resolve the name to an analysis-local `OperationId`. The ID uses the
   transaction stamp and declaration index. Rechecking identical bytes
   creates distinct IDs. `Analysis::operations` lists declarations in order.
   `Analysis::operation` rejects foreign IDs. `Analysis::prelude` supplies
   the source and revision for declaration spans.
2. Schedule the argument once and consume its stored judgment. Unify the
   argument with a fresh copy of the input type at the argument span.
   Construct the declared result type. Each occurrence gets its own fixed
   effect row with typed labels. Its origin is the requiring `perform`
   expression. This keeps the use site in a conflict after rollback.
3. Join the argument evaluation on the left with the operation row on
   the right. `Analysis::performed(expr)` retains that ordered join,
   both judgments, the declaration ID, the declared row and the use span.
   Read the name and argument spans from `Expression::Perform` on the same
   occurrence. The checker retains the join even after an empty operand
   disappears from the physical row.

The [source controls](../../glia/frontend/tests/fixtures/operation_cases.rs)
use caller-supplied signatures. The following effects describe evaluation
of the expression, including earlier stages of the same application.

| Expression | Result | Immediate effects |
|---|---|---|
| `apply (func x -> x) 0` | `i32` | ε₁ = ∅ |
| `ignore emit` | `unit` | ∅ |
| `apply emit ()` | `unit` | ε₂ = {output} |
| `emit (perform IO::read_digit ())` in the grouped fixture | `a →{output} unit` | {input} |
| Each subsequent `write ()` | `unit` | {output} |
| `make ()` in the returned-function fixture | `i32 →{output} unit` | ∅ |
| `make () (perform IO::read_digit ())` | `unit` | {input, output} |
| `perform Log::read (perform Sensor::read ())` | `unit` | {input, suspend, fail(ReadError), output, fail(WriteError)} |

The two uses of `apply` have independent callback rows. The grouped
fixture constrains the unused parameter to `unit` on the first call of
the bound partial application. The body effect occurs on each completed
call. The argument effect belongs to construction alone.

### Recovering a writer after a merge

In the [writer regression](../../glia/frontend/tests/fixtures/operations.rs),
`left ()` and `right ()` each return a local function `k`. Both use the same
operation declaration. One performs a write of 7 and the other writes 8.

```glia
let defer f = func () -> f ()
let main () =
  let g = left () in
  let ret () = g in
  ret () (let _ = defer g in ())
```

Checking `defer g` changes the representative of the first stage's
result arrow. Constructing the deferred function has an empty effect.
The direct control `g ()` keeps the original fixed row and
`JoinSource::Call`. The computed control and the second stage retain
`JoinSource::Row` with the winning arrow's latent variable.

The test first follows the reference to `ret`, its captured use of `g`,
the initializer's producer binding, and the producer's returned `k`.
Nested instance correspondence and the joins for `k` identify the exact
`OperationUse`. Swapping producers changes the selected occurrence.
The test then checks the equality between the winning latent row and
the selected writer's fixed row. Both candidates carry `output`.

This establishes a static path for these straight-line calls. An indirect
row alone supplies no call ID or general execution trace. The
[operand-order fixture](../../tests/glia/conformance/m1/operand-order.glia)
checks ordered joins across the callee, supplied arguments and returned
functions. Observing `1234`, once-only argument evaluation and actual
runtime authority requires execution of lowered programs.

## Identity example

The [55-byte file](../../glia/frontend/tests/fixtures/identity.glia) yields
the following observations. Spans are half-open UTF-8 byte ranges. The
type variable belongs to the declaration. Each call gets a distinct
instance linked to the same binder.

| Source | Span | Inferred type | Immediate effects |
|---|---|---|---|
| `id` binder | 4..6 | ∀a. a →{} a | ∅ |
| `x` reference | 11..12 | a, bound at 7..8 | ∅ |
| `main` binder | 18..22 | unit →{} unit | ∅ |
| `id 42` | 38..43 | i32 | ∅ |
| `id ()` | 49..54 | unit | ∅ |

`Binding::allocation` counts newly allocated types, rows and equalities
over each declaration interval. Nested intervals overlap. Here `id`
allocates two types including its parameter. `main` allocates eight
including three for the discarded initializer. The shared empty row
predates both declarations. Neither allocates rows or records equalities.

## Bounds and replay

An explicit stack schedules syntax visits and continuations. The
transaction charges fact-table initialization, each task, alias group
inspection and lexical search, including equal-length name comparisons.
Graph operations share that counter. Scope search is linear in lexical
depth and repeated searches can be quadratic. On wasm32 each expression
slot uses 92 bytes (previously 116), each binding 56, each parameter
20 and each pending task 124. Each stage adds 84 bytes. These counts
exclude spare vector capacity. Parameter type and arrow allocations
charge work per parameter. Each stage has its own charged task.
Each `OperationUse` adds 76 bytes. Each parsed declaration occupies 132
bytes plus its owned strings and effect list. The checker charges each
declaration, candidate and equal-length name comparison. Duplicate checking
can visit a quadratic number of candidates. Lookup scans the selected
prelude once per occurrence. Only used signatures allocate solver rows
and intern labels. All checker vectors reserve fallibly. On failure the transaction
drops and no tentative facts escape. The file API starts
with a fresh graph. It does not implement session rollback.

With the [P3 prerequisites](parser.md#replay), run from the repository root.

```sh
cargo test --locked -p glia-frontend --test source --test source_controls --test staged --test operations --test conflict_allocation -- --nocapture
make test-glia-parser
```

### Staged application baseline at `567a094b`

The [source probes](../../tests/glia/parser/src/analysis.rs) receive actual
file bytes in ordinary P3 Cells. R selects full discovery and S calls
`analyze`. The harness checks judgments before releasing the analysis.
Work counts exclude parsing and subsequent inspection. Fuel lower bounds
include input, parsing, checking, inspection, cleanup and reporting.

| Source | Planner | Stages | Work | Visits | Type / row slots | Local / fallback | Fuel lower bound | Pages | Peak bytes requested |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|
| [Unit](../../tests/glia/conformance/m1/unit-main.glia) | Full | 0 | 27 | 5 | 3 / 1 | — | 125,467 | 17 | 10,793 |
| Unit | Guarded | 0 | 28 | 5 | 3 / 0 | 1 / 0 | 124,364 | 17 | 10,793 |
| Identity | Full | 2 | 116 | 16 | 12 / 2 | — | 207,814 | 17 | 14,515 |
| Identity | Guarded | 2 | 111 | 10 | 10 / 0 | 2 / 0 | 204,547 | 17 | 14,515 |
| Shadowing | Full | 1 | 96 | 19 | 12 / 2 | — | 190,479 | 17 | 14,089 |
| Shadowing | Guarded | 1 | 87 | 11 | 9 / 0 | 2 / 0 | 186,417 | 17 | 14,089 |
| Capture | Full | 2 | 186 | 50 | 24 / 6 | — | 229,569 | 17 | 15,521 |
| Capture | Guarded | 2 | 155 | 25 | 16 / 3 | 2 / 1 | 219,927 | 17 | 15,521 |
| [Merged call](../../glia/frontend/tests/fixtures/merged-call.glia) | Full | 4 | 417 | 95 | 51 / 7 | — | 349,871 | 17 | 20,252 |
| Merged call | Guarded | 4 | 385 | 70 | 42 / 4 | 3 / 1 | 339,920 | 17 | 20,252 |
| [Apply](../../glia/frontend/tests/fixtures/apply.glia) | Full | 5 | 417 | 74 | 40 / 9 | — | 344,233 | 17 | 19,825 |
| Apply | Guarded | 5 | 392 | 55 | 34 / 6 | 2 / 1 | 336,845 | 17 | 19,825 |
| [Explicit](../../glia/frontend/tests/fixtures/eta.glia) | Full | 4 | 261 | 63 | 34 / 3 | — | 287,566 | 17 | 18,430 |
| Explicit | Guarded | 4 | 204 | 19 | 19 / 0 | 3 / 0 | 268,720 | 17 | 18,430 |
| [Nested](../../glia/frontend/tests/fixtures/nested.glia) | Full | 7 | 359 | 86 | 38 / 18 | — | 332,321 | 17 | 20,182 |
| Nested | Guarded | 7 | 289 | 36 | 23 / 8 | 2 / 0 | 314,607 | 17 | 20,182 |
| Wide 64 | Full | 64 | 1,059 | 5 | 195 / 1 | — | 936,002 | 18 | 63,687 |
| Wide 64 | Guarded | 64 | 1,124 | 5 | 195 / 0 | 1 / 0 | 937,908 | 18 | 63,687 |
| Wide 256 | Full | 256 | 4,131 | 5 | 771 / 1 | — | 3,245,668 | 21 | 224,583 |
| Wide 256 | Guarded | 256 | 4,388 | 5 | 771 / 0 | 1 / 0 | 3,254,903 | 21 | 224,583 |

Apply retains five stages (420 bytes), including the call inside the
helper. Two declarations use local planning. The two callback equations
in `main` force full discovery there. The three guard attempts cost four
units in total and the fallback cost 79. The [bound partial
control](../../glia/frontend/tests/fixtures/weak.glia) rejects the second
use after 111 units with either planner. Failed analyses publish no stages.

Wide applies one literal to 64 or 256 unit arguments. The stage records
occupy 5,376 or 21,504 bytes. The guard inspects the argument merges even
though the file contains only `main`. At 256 arguments the guard costs
258 units and saves one row slot. This workload pays more for guarded
planning than for full discovery.

In `let pass f = let call x = f x in call ()`,
checking `f x` refines an older variable to an arrow containing a local
type. The guard charged seven units across three attempts. Full discovery
for the inner declaration cost another 21. The callback and both functions
retain the same unknown latent effect. The unit fixture shows that the
guard can add work on a small declaration.

[Native tests](../../glia/frontend/tests/source.rs) check occurrence identity,
source isolation, the entry type, empty rows and deep syntax. The
[scope controls](../../glia/frontend/tests/source_controls.rs) include
shadowing, weak aliases, late capture and errors in unused initializers.
The [fault sweep](../../glia/frontend/tests/conflict_allocation.rs)
exercised 97 post-parse allocation failures and 658 work cutoffs across
identity, higher-order application and capture. Every retry succeeded
with exactly the original successful allowance.

The [merged call checks](../../glia/frontend/tests/fixtures/merged_call.rs)
verify that passing `g` to `apply` changes the representative. The later
`g ()` retains its own instance ID and the original empty latent row.
The native variable control checks the fallback when the losing node
still stores a variable.

The [staging tests](../../glia/frontend/tests/staged.rs) exercise
parameter shadowing, captured variables, shared and independent callback
rows, indirect calls and error order under both planners. The native stack
control checks 2,048 arguments and 2,048 nested literals on a 128 KiB stack.

The ordinary suite ran 188 cases, including 36 source cases. Compared with
`8ce9fea5`, the 20 existing source cases retained their outcomes, work,
planning counters and pages. Peak requested memory changed by −136 to
+208 bytes. Fuel lower bounds increased by 1.54% to 2.75%.

The [measurement replay](../../tests/glia/measure.py) retained all 98 graph
pairs. Outcomes, failure locations, counters, work and requested memory
matched `8ce9fea5`. Mode J on `unary1024` used 35 pages instead of 34.
All other page counts matched. Fuel lower bounds changed by −1.14% to
+0.08%. The shared test component grew from 346,358 to 365,182 bytes.
The component includes the probe code. These cross-build measurements
cannot isolate inference costs or establish production qualification.

### Operation measurements (2d.3)

Run `python3 tests/glia/measure.py` for the paired graph replay.
The ordinary suite ran 216 cases, including 64 source cases. K selects
full planning and L uses the default planner. The 28 new cases send
the fixture identifier, prelude and command bytes in one request. Both
planners produced the expected judgments or rejections on all 14 inputs.
The [guest assertions](../../tests/glia/parser/src/analysis.rs) also check
the requiring operation in a conflict between two callback types.

Each pair below lists full then guarded planning. The two planners used
the same pages and peak requested bytes for each row in the table.
Fallback counts refer to guarded planning.

| Source | Work | Planning visits | Fallbacks | Fuel lower bound | Pages | Peak bytes requested |
|---|---:|---:|---:|---:|---:|---:|
| Nested operations | 110 / 110 | 11 / 8 | 0 | 319,226 / 319,082 | 17 | 14,165 |
| Typed failures | 131 / 132 | 11 / 8 | 0 | 328,212 / 328,106 | 17 | 14,714 |
| Callbacks | 639 / 569 | 127 / 77 | 1 | 594,299 / 574,954 | 18 | 27,621 |
| Grouped partial | 272 / 250 | 37 / 18 | 0 | 439,493 / 433,173 | 18 | 20,522 |
| Returned function | 222 / 199 | 37 / 18 | 0 | 392,604 / 386,235 | 17 | 18,499 |
| Operand order | 462 / 383 | 82 / 25 | 0 | 560,662 / 537,531 | 18 | 28,224 |
| Second-stage right writer | 981 / 693 | 338 / 135 | 1 | 742,555 / 665,851 | 18 | 31,771 |

On nested typed operations, the native fault sweep failed each of 32
post-parse allocations per planner. It also checked 170 guarded and 203
full work cutoffs. Every retry used the exact successful allowance and
rejected stale binding and declaration IDs.

Compared with `567a094b`, all 98 graph pairs preserved outcomes, failure
locations, counters, work and requested memory. The five expansion graphs
and both private depths completed under the default policy. Graph fuel
lower bounds decreased by less than 0.34%. Only `unary512` in mode J
changed pages, from 25 to 26.

The 36 earlier source cases preserved outcomes, work, planning counters,
stage counts and peak requested bytes. The merged-call control used 18
pages instead of 17 under both planners. Other page counts matched.
Source fuel lower bounds increased by 0.02% to 0.39%. The shared test
component grew from 365,182 to 394,537 bytes, including new guest
assertions. These measurements do not isolate the cost of the checker.
Production qualification remains open for integrated source inference,
diagnostic rendering and end-to-end P3 execution.

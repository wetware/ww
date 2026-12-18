# First source judgments (2d.1)

[`analysis::analyze`](../../glia/frontend/src/analysis.rs) checks one
command file. Pass UTF-8 source, a caller-owned revision number and a
mutable work allowance. Parsing uses the existing [arena and input
limits](parser.md). The [checker](../../glia/frontend/src/analysis/check.rs)
uses one graph transaction with [guarded planning](schemes.md#guarded-planning).
Use `analyze_with_planning` and `Planning::Full` for the same source
and replay policy with full capture discovery.

The slice covers sequential explicit unary definitions, value and local
bindings, discards, unqualified names, unit, signed i32 literals, grouping
and unary calls. It checks every initializer, including unused ones.
The command entry is `let main () = ...` with unit result. Multiple entry
definitions are outside this slice. Unsupported constructs such as
`perform`, qualified names, `func`, `!pure`, multiple parameters or arguments,
pairs and arithmetic return `Failure::Unsupported`. The checker retains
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
  arena identity. A local let records the introduced binding. A function
  records its parameter binding when there is a binder. Read each
  binding's judgment, scheme correspondence and use sites through the
  existing graph APIs. IDs from another analysis fail even at the same
  revision and byte offsets.
- Each expression records its lexical scope, type and immediate effect.
  Scope links walk visible `BindingId` values from nearest to oldest.
  An initializer sees the previous scope. Its binder becomes visible
  after checking and a discard never enters lookup. A reference records
  the particular `InstanceId`. Groups preserve that occurrence.
- A function declaration starts before its parameter is allocated.
  The parameter is monomorphic in the body. The enclosing function freezes
  with the body's effect as its latent row and empty evaluation effects.
  Direct aliases inherit their target's scheme. A computed value such as
  `id id` remains monomorphic. Calls check the callee before the argument.
  Each call records both input judgments, the invoked latent row and
  the result judgment. Ordered joins combine evaluation and call effects.

For a named call, the checker uses the resolved arrow to check the argument
and obtain the result type. It reads the instance's own node for
[call provenance](schemes.md#logical-joins-and-physical-rows-2c4).
If that node stores an arrow, the application fact and the final join
retain its latent handle. The join records `JoinSource::Call` even if a
different arrow won a merge. Unification equates the two latent rows.
If the instance node still stores a variable, only its representative
has an arrow. The checker uses the resolved row without a call link.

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
slot uses 116 bytes, each binding 56 and each pending task 132, before
spare capacity. All checker vectors reserve fallibly. On failure the
transaction drops and no tentative facts escape. The file API starts
with a fresh graph. It does not implement session rollback.

With the [P3 prerequisites](parser.md#replay), run from the repository root.

```sh
cargo test --locked -p glia-frontend --test source --test source_controls --test conflict_allocation -- --nocapture
make test-glia-parser
```

The [source probes](../../tests/glia/parser/src/analysis.rs) receive actual
file bytes in ordinary P3 Cells. R selects full discovery and S calls
`analyze`. The harness checks judgments before releasing the analysis.
Work counts exclude parsing and subsequent inspection. Fuel lower bounds
include input, parsing, checking, inspection, cleanup and reporting.

| Source | Planner | Work | Visits | Type / row slots | Local / fallback | Cell fuel lower bound | Peak requested bytes |
|---|---|---:|---:|---:|---:|---:|---:|
| [Unit](../../tests/glia/conformance/m1/unit-main.glia) | Full | 27 | 5 | 3 / 1 | — | 122,345 | 10,769 |
| Unit | Guarded | 28 | 5 | 3 / 0 | 1 / 0 | 121,038 | 10,769 |
| Identity | Full | 116 | 16 | 12 / 2 | — | 203,374 | 14,355 |
| Identity | Guarded | 111 | 10 | 10 / 0 | 2 / 0 | 200,474 | 14,355 |
| Shadowing | Full | 96 | 19 | 12 / 2 | — | 186,043 | 13,881 |
| Shadowing | Guarded | 87 | 11 | 9 / 0 | 2 / 0 | 181,818 | 13,881 |
| Capture | Full | 186 | 50 | 24 / 6 | — | 225,276 | 15,361 |
| Capture | Guarded | 155 | 25 | 16 / 3 | 2 / 1 | 215,635 | 15,361 |
| [Merged call](../../glia/frontend/tests/fixtures/merged-call.glia) | Full | 417 | 95 | 51 / 7 | — | 344,563 | 20,308 |
| Merged call | Guarded | 385 | 70 | 42 / 4 | 3 / 1 | 334,426 | 20,308 |

All ten runs used 17 pages. In `let pass f = let call x = f x in call ()`,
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
exercised 48 post-parse allocation failures and 266 work cutoffs across
identity and capture. Every retry succeeded with exactly the original
successful allowance.

The [merged call checks](../../glia/frontend/tests/fixtures/merged_call.rs)
verify that passing `g` to `apply` changes the representative. The later
`g ()` retains its own instance ID and the original empty latent row.
The native variable control checks the fallback when the losing node
still stores a variable.

The ordinary suite ran 172 cases, including 20 source cases. The
[measurement replay](../../tests/glia/measure.py) retained all 98 graph
pairs. Compared with `2f6fb3ea`, outcomes, failure locations, counters,
work, peak and retained requests and pages matched. Fuel lower bounds
changed by −7.12% to +3.02%. The shared test component grew from 317,896
to 346,358 bytes. These figures include the probes. They do not measure
an integrated compiler or establish production qualification.

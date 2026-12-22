# Bounded effect schemes

Each graph selects one replay policy for its lifetime. The constructor
does not change how a caller [builds a union](effects.md#construction-boundary).

| Constructor | Replay policy |
|---|---|
| `Graph::reference()` | Full ordered replay. Pair with `Transaction::union` for the unsimplified reference. |
| `Graph::factoring()` | [Independent private components](#exact-private-component-factoring-2c3) only. |
| `Graph::summarizing()` | Factoring followed by [bounded projection](#connected-private-witnesses-2c5a) only. |
| `Graph::covering()` | Factoring and bounded projection, then [ordered covering prefixes](#ordered-covering-prefixes-2c5b1) when projection declines. |
| `Graph::default()` or `Graph::endpoints()` | Try [certified pinned endpoints](#pinned-endpoints) when ordered covering declines. |

See the [projection](projection-measurements.md),
[covering-prefix](prefix-measurements.md) and
[endpoint measurements](endpoint-measurements.md) for costs and limits.

Checkpoint 2c.2 of [#866](https://github.com/wetware/ww/issues/866) implements
[freezing and instantiation](../../glia/frontend/src/types/schemes.rs) for
checker-supplied judgments. The engineering base is `20f34220` on
`glia/first-command`, including [checked inspection](https://github.com/wetware/ww/pull/1036).
The reference materializes every use in the [existing graph](effects.md).
The checker still supplies lexical resolution, syntax classification, source
revisions, expression and application judgments, unification and pins.

The [first source checker](source-analysis.md) supplies these judgments
for a subset of command files. It retains syntax, binding identities and
expression facts for inspection after commit.

## Declaration and capture boundary

1. Call `Transaction::declaration` before allocating any local type or row
   for the RHS. Keep ambient inputs outside this boundary. Close nested
   declarations in reverse order. A mark belongs to one transaction.
2. Check the entire RHS, including unused definitions. Call `freeze` with
   its `Judgment` and declaration `Origin`. The caller selects
   `Initializer::Function` only for explicit arguments and function literals.
   Select `Initializer::NonexpansiveProduct` only after proving both
   fields are [nonexpansive](source-analysis.md#ordered-products-2d6a2).
   The graph checks that the resolved export is a product. Both fields
   share one plan and substitution.
   Partial applications, effectful initializers and other expressions keep
   a shared monotype. An empty evaluation row alone confers no eligibility.
   Use `alias` directly for a resolved reference. Each alias gets a distinct
   `BindingId`, a pure lookup and a link to its target. It inherits the
   original plan or weak handle without a new generalization pass.
3. For eligible declarations, the full scan resolves every older type
   **after** checking.
   [Guarded planning](#guarded-planning) can prove this scan redundant.
   Follow its current children and latent rows. A local arrow can win a
   union by rank against an older variable. Its argument, result and row
   operands then belong to the exterior too. All earlier rows are exterior,
   including operands used only in older equations. A descending scan of
   new rows closes the additional captures under both operands of each
   union. No row points forward.
4. Only then walk the exported type. Stop at the first captured root on
   each path. Save each distinct local shape once in postorder with resolved
   child handles. Subsequent unification can change the graph without
   changing this snapshot. Mark local latent rows and **both endpoints of
   every RHS equality**, including those inside nested declarations.
   Follow unions through `Transaction::inspect`. Retain the immutable
   equality range and a reverse topological list of local row handles.
   Fixed sets keep their labels, typed arguments and origins.

The graph retains the original declaration and equations. The initializer's
evaluation belongs to that declaration. Looking up the value does not repeat
its evaluation. `Graph::initializer` exposes the checked judgment, declaration
site and direct alias target. Its type handle remains live in the graph.

## Guarded planning

Since 2c.6.1, `Graph::begin` selects `Planning::Guarded` for every replay
policy. Function initializers that fail the guard use the full scan.
`Graph::begin_with_planning` accepts `Planning::Full` or `Planning::Guarded`
for one transaction. Explicit full planning bypasses the guard entirely.
Use the same graph constructor and union operations when comparing planners.
The [measurements](planning-measurements.md) separate
the guard's cost from the cost of the full scan after a decline.

### Why the local walk is sufficient

At declaration entry every existing parent, shape and row expression
references only existing handles. Save the length of the transaction's
undo trail alongside the type, row, equality and occurrence boundaries.
After checking the entire RHS, validate the mark and judgment as usual.
Charge one step for the guard. If the RHS recorded **any** equality,
use the full scan. This includes nested obligations and leaves all row
classifiers on the complete visit table.

Otherwise inspect only the trail suffix since entry. Charge one step
per inspected merge, including the first disqualifying merge. Decline
in either of these cases.

- The losing root predates the mark. Its parent can now be local.
- The winning root predates the mark and its **previous** shape was
  `Shape::Variable`. Its new shape can reference local children and rows.

Both tests matter. Unifying an older variable and a fresh arrow can
select either winner on a rank tie. In both orientations the exported
type can expose the operands of the arrow's latent union separately.
Freshening either operand would lose sharing. Even a refinement with
no fresh row can expose local types. Conversely, an older concrete
`I32` can win against a fresh argument without introducing any edge.
A new fixed row alone cannot make an earlier handle reach a local node.

[The unifier](../../glia/frontend/src/types.rs) uses no path compression.
`solve` logs the loser and the previous winner shape before every merge,
including recursive child equations. A nonvariable winner retains its
shape. Rank and traversal marks do not affect reachability. Revisit this
proof before adding any parent or shape write outside that log.

On success no first edge can cross from the old type graph to a new
node. Rows are immutable and unions reference earlier operands. Thus
full discovery would capture every older representative and row and no
local representative or row. The [walker](../../glia/frontend/src/types/schemes.rs)
resolves each handle **before** testing the boundary. This also covers
a local handle whose representative is old. Only visit-table offsets
are relative. Both planners walk the same local DAG in resolved postorder
and close local union operands in descending order. They retain the same
absolute handles, substitution intervals, nested uses and join order.
Consequently freeze, replay and correspondence see the same inputs.
The original obligations, persistent pins and solver ordering are intact.

Each inner mark tests its own suffix. The outer mark still includes every
inner mutation. Alias lookup, weak identities and shadowed binding IDs
use their existing paths. A decline starts full discovery before any
local scratch allocation or plan write. It never refunds work. Exhausting
work or failing an allocation poisons the transaction. Dropping it restores
the graph and a retry gets a distinct birth stamp. Guard charges can move
a resource cutoff even when both planners would choose identical plans.

[Same-graph snapshots](../../glia/frontend/src/types/schemes/planning_tests.rs)
compare complete frozen plans and backing slices under all five replay
policies. [Public tests](../../glia/frontend/tests/planning.rs) check
capture slots, ordered mappings, nested instances and mandatory evidence.
[Fault tests](../../glia/frontend/tests/conflict_allocation.rs) exercise
both successful eligibility and rejection at the last merge.

## Use, evidence and rollback

`instantiate` returns a distinct `Instance` with its binding, origin and type.
Read the row list backwards. Allocate each local unknown once, including
private witnesses, and rebuild each union from mapped children. Replay all
equalities using the same map. Allocate the frozen shapes in postorder,
mapping each local type once and reusing the row map at every arrow stage.
Captured handles and fixed rows map to themselves. Neither the declaration
nor the plan records a satisfying assignment.

For example, require A ∪ H = {output} and H ∪ B = B. With A empty and B
writing, H must write. Reversing A and B forces H empty. The two uses can
coexist. Sharing H loses both mixed orders. Copying equality endpoints
alone can discard the union relation entirely.

The transaction owns every tentative binding, occurrence and plan entry.
`commit` checks all pending effects even if nobody used the binding. A failed
operation poisons the transaction. An unclosed declaration blocks commit.
Drop or `probe` restores the scheme buffers alongside the existing
type trail and effect tables. Birth stamps reject stale and foreign IDs
even after slot reuse. Rollback preserves capacity and spends no new work.

Each instance records its contiguous replayed equality range. The solver
propagates the latest causal equality and the latest causal replayed equality
independently, taking both maxima at a union. `Conflict::primary` identifies
the latest equality's use site for replay, otherwise its supplied origin.
The first absence step owns the latest causal replay's original equation,
instance, alias and original binding IDs and sites when present. The link
survives truncation and rollback. Later steps describe their own subproofs.
[Checkpoint 2c.2a](effects.md#mandatory-rejection-evidence-2c2a) also
copies each explicit pin bit at replay and tracks the selected pin separately.
The caller retains source texts and must attach use sites to additional
constraints and type mismatches. This bounded evidence does not reconstruct
every nested use or every prior constraint.

## Declaration-to-instance correspondence (2c.2b)

The engineering base is `c3576660` on `glia/first-command`, the merge of
[2c.2a](https://github.com/wetware/ww/pull/1051).
[Integration Fast CI passed](https://github.com/wetware/ww/actions/runs/50175329865).

Call [`Graph::correspondence`](../../glia/frontend/src/types/schemes/correspondence.rs)
with a committed `InstanceId` and the caller's remaining work. The view borrows
the graph and counter. `Graph::instance` identifies the use, its origin and
the binding actually used. Follow `Graph::initializer` for direct alias targets
and sites. The view's `declaration` identifies the original binding. Its
`root` is the resolved handle at freeze time. Weak bindings and their aliases
share the original type, have no frozen root and emit no mappings.

- `visit` emits local types, local rows and obligations in that order. Each
  group follows its own allocation order. Each type entry includes the frozen
  shape. A child in that shape names a declaration handle. Repeated children
  map to the same fresh handle within a use. A frozen variable stays visible
  after `Transaction::resolve` reports unit or two uses unify.
- `type_slot` and `row_slot` query exact declaration handles. `Fresh` includes
  private witnesses and reconstructed unions. A shared handle must occur at
  the frozen root, in a saved shape, as a local union operand or as an
  equation endpoint. Shared fixed rows return `Fixed`. Other shared handles
  return `Captured`. The scan stops at the first shared handle on each path.
  An unused slot or a child reachable only beyond that boundary returns
  `None`. Use `Transaction::inspect` on retained rows for ordered operands,
  repeated operands, typed labels and origins.
- Each `Obligation` pairs the declaration equation with its replay, including
  the explicit pin bit, instance and zero-based ordinal in that declaration.
  `trace` follows one ordinal from the selected use back through earlier
  replays. The ordinal can change at each level. Equal spans or identical
  equations do not identify a replay. An absent ordinal returns `false`.
  The checker supplies no source application roles at this checkpoint.

### Replay layout and lifetime

Record the lengths of the type and row tables immediately before replay.
For a fresh slot, add its allocation ordinal to the corresponding base and
use the instance's transaction birth stamp. Types follow the saved plan
forward. Rows follow it backwards. Replay allocates exactly once per saved
slot with no interleaving in either table. The equality interval has one
entry per original equation in forward order. Replay checks all three
counts before publishing a use. Graph caps bound each index, range sum and
work debit on wasm32. The counts alone cannot detect permutations.

Committed tables are append-only. Moving a vector preserves indices.
Refinement changes representatives and leaves the saved plan intact.
Rollback truncates uses with their slots and retains buffer capacity.
`InvalidHandle` rejects expired or foreign identities even after slot reuse.
Extract borrowed evidence while the graph is live. A failed trial publishes
no view. Its [owned conflict evidence](effects.md#mandatory-rejection-evidence-2c2a)
survives graph destruction independently.

## Resources

The [graph quotas](effects.md#resource-bounds) remain unchanged.
`SchemeLimit` bounds bindings, uses, nested declaration depth and saved
type shapes separately at `MAX_NODES` (131,072), and saved row handles at
`MAX_ROWS` (65,536). Nested plans share those aggregate storage caps.
`WorkLimit`, allocation and graph limits give no language verdict.

The two `u32` bases match Lincoln's eight additional bytes per use.
`Use` grew from 64 to 72 bytes on ARM64 macOS and from 44 to 52 on wasm32.
At the use cap the increase is 1 MiB, including capacity retained after
rollback. At 2c.2 the pinned wasm32 layouts also required 108 bytes per binding,
36 per saved type and 8 per saved row. Together these four buffers can
request 25 MiB at their caps, before resize overlap. For current layouts see
[planning measurements](planning-measurements.md). Freeze uses one visit
byte per type and row in the graph or, on guard success, in the declaration
interval. Both planners also use the unifier's iterative traversal stack.
Replay reserves 12 bytes per type and row allocated in the RHS interval,
including unused slots and late captures. At maximum these dense tables need 2.25 MiB. At 2c.2 per-row
solver state took 24 bytes and each diagnostic step took 92 bytes. See
[current effect bounds](effects.md#resource-bounds) for 2c.2a.

The same caller counter pays for declaration and use operations, dense
scratch initialization, finds, type exits, row scans, inspections, equality
scans and graph construction. Each equality link visit includes a bounded
binary search over at most 131,072 ordered use ranges. Proof steps cover
the same lookup. All growing buffers reserve fallibly. Full exterior scans
can be quadratic across declarations. Flattening repeated uses can expand
exponentially. The aggregate capacities plus the existing graph can exceed
the checker planning allowance. Logical charges omit allocator movement,
fragmentation, retained capacity and whole-compiler cleanup costs.

Inspection uses constant stack space and allocates no buffers. The caller
pays for any storage or processing in callbacks. Lookup costs one unit.
For T local types, R local rows and E equations, `visit` prepays T + R + E.
A valid slot query costs one validation plus a visit. Repeated queries can
be quadratic. Prefer one visit for bulk inspection. `trace` costs one
ordinal check and, for an existing path of D replay edges, 2 × (D + 1)
range lookups. Each lookup takes at most 18 probes. A first pass charges
for both passes and checks strictly decreasing equation indices through
the terminal equation. The second pass emits the same immutable path.
`WorkLimit` delivers no partial visit or trace. Retry with sufficient work.

## Checks and replay

Run the [effect replay commands](effects.md#verification-and-replay) with
the same toolchain. To isolate the reference and print expansion counts, run

```sh
cargo test --locked -p glia-frontend --lib correspondence -- --nocapture
cargo test --locked -p glia-frontend --test correspondence --test schemes --test scheme_oracle --test factoring_metrics -- --nocapture
cargo +nightly-2026-08-30 rustc --locked -p glia-frontend --lib --target wasm32-wasip3 -Zbuild-std=std,panic_abort -- -Zprint-type-sizes
make test-glia-parser
wc -c target/glia/parser.wasm
```

[Native controls](../../glia/frontend/tests/schemes.rs) cover captures,
aliases, exact matching, a shared 32,768-level DAG, work cutoffs, pin
evidence at the first decisive budget, storage failure and retry.
The [independent oracle](../../glia/frontend/tests/scheme_oracle.rs)
enumerates 1,807 one-label relations. Direct equations and continuation
parameter unification each matched 3,519 admissions among 3,614 unused
observations and 34,191 among 57,824 two-use observations. An impossible
declaration rules out its observations immediately. Sharing neither, one
or both public rows admitted 9, 5 and 3 combinations. Incorrectly sharing
the private witness admitted 7. Losing union operands admitted pure/pure.

The tests parse both original Lincoln sources. Separate hand-built graphs
model the ordered callback effects and wrapper fan-out. These omit source
inference and some application rows. Both exhausted 65,536 physical rows
before solving under one 2,097,152-unit allowance per graph.

| Source | First failing wrapper | Tentative equalities | Work |
|---|---:|---:|---:|
| [867 bytes](../../glia/frontend/tests/fixtures/residual15.glia) | 13 | 49,094 | 604,234 |
| [348 bytes](../../glia/frontend/tests/fixtures/pin348.glia) | 6 | 24,593 | 351,090 |

At 2c.2 on ARM64 macOS, 73 native tests, one doctest, 35 structural fixtures and
48 ordinary Cell cases passed. The [scheme case](../../tests/glia/parser/src/effects.rs)
freezes 16,384 shared unions. A third use reaches `RowLimit`. After rollback,
two instances admit opposite choices in the same graph. Setup, failure
and retry charged 507,996 units. The harness measured a fuel lower bound
of 138,632,651, 97 pages and 5,056,444 peak requested bytes. The entire
probe component measured 207,215 bytes, SHA-256
`41eb793256f675fe128bf4e1817c5fa6ad2b9a96badbc209ff51900a2489e32d`.

### Correspondence checks

The [unit controls](../../glia/frontend/src/types/schemes/correspondence/tests.rs)
compare reconstructed handles with the actual dense substitutions before
replay drops them. They also check equation endpoints, origins and pin bits.
Two uses share a transaction stamp with unrelated allocations between them.
Separate assertions check omitted slots, late captures, sharing and live
shapes before and after refinement. This instrumentation runs only in tests.

The [nested controls](../../glia/frontend/tests/correspondence.rs) match
Lincoln's depth of 257 uses. Each of two obligations costs 518 units
including lookup. At 517 neither trace calls the visitor. A separate case
puts identical equations before the inner use to change its ordinals.
The [ordinary Cell](../../tests/glia/parser/src/effects.rs) visits one type,
four rows and two equations. Lookup and visit exhaust seven units without
output and succeed at eight.

At 2c.2b on ARM64 macOS, 83 native tests, one doctest, 35 structural
fixtures and 49 ordinary Cell cases passed. Both expansion controls above
still returned `RowLimit` at the recorded levels, equality counts and work.
The probe grew from 208,650 to 218,691 bytes including the new case.
SHA-256 was `1d383e589531cad155bd042431b2b810e8dfe79c19c16943fbdb58c95cba793e`.

| Cell case including setup and retries | Charged work | Fuel lower bound | Pages | Peak requested bytes |
|---|---:|---:|---:|---:|
| correspondence | 145 | 122,061 | 17 | 11,372 |
| scheme | 507,998 | 141,176,079 | 118 | 5,253,588 |
| combined | 1,703,925 | 539,706,949 | 469 | 27,025,942 |

Lincoln subsequently reported a successful clean replay of the prior
combined campaign with `./replay.sh --previous` after the original shell
error. Production resource qualification remains open for integrated
inference, physical row growth, retained capacity, cumulative work,
diagnostics under interruption and actual integrated P3 Cells.

## Before factoring

Checkpoint 2c.3 must preserve the original obligations, their order, pin
bits, declaration and alias sites, distinct uses, frozen slot roles and
sharing boundaries. Factoring a private witness can remove its slot and
its equations. Interleaving, deduplication, compaction, merged replay or
reordering can also invalidate the bases or equality intervals.

Before changing that layout, supply an explicit mapping or audit another
reconstruction against the reference. Account for each retained or removed
slot and equation, including the relation between shared physical records
and distinct logical occurrences. Never infer ownership from proximity.
Decline a rewrite when required correspondence cannot be established.
Limit any optional attribution to what the mapping supports. Compare
admissions and evidence against the reference before qualifying a rewrite.

## Exact private-component factoring (2c.3)

The engineering base is [`02c52d33`](https://github.com/wetware/ww/commit/02c52d3360bf40fb9b08ff6eff237289b7786bcc),
the merge of [2c.2b](https://github.com/wetware/ww/pull/1055).
[Integration Fast CI passed](https://github.com/wetware/ww/actions/runs/50286729227).
All three policies use the same capture discovery, solver, quotas,
transaction and ordered replay code. Both policies with factoring
build omission maps. Full reference replay skips classification.

### Independence and consistency

[Classification](../../glia/frontend/src/types/schemes/factoring.rs)
runs after the full reference plan, when both local rows and equations
exist. Start with one component per local nonconstant row.

1. Connect every union result to both operands and every equality endpoint
   to its peer. Treat the edges as undirected, including repeated operands,
   nested declarations and replayed constraints. Scan even unused local
   unions. This can conservatively connect two otherwise independent parts.
2. Keep any component touching an older nonconstant row, a late capture,
   a latent row in any exported shape or the initializer evaluation row.
   The earlier capture walk already closed over resolved exterior types and
   union operands. This covers older weak bindings and equation operands
   without relying on names, current representatives or a chosen solution.
3. Fixed sets are immutable parameters. Sharing a constant creates no
   variable dependency. Record its full typed label mask on each incident
   component. Keep components touching two different masks. Keep equations
   between shared endpoints. The classifier never substitutes a constant
   for a row or simplifies a union.
4. Omit only the replay slots and equations of the remaining components.
   Every original stays in the graph for the normal transaction check,
   including obligations of unused declarations. An inconsistent component
   cannot pass step 3. No extra solve or early conflict changes which
   declaration or use supplies the mandatory evidence.

For each omitted component, assign every unknown its single incident
constant, or the empty set if none occurs. Every union then has that
value and every equality holds. This certificate works for future labels
too. For **every joint assignment** of public and shared variables satisfying
the retained equations, extend the assignment independently with these
witnesses. Conversely, restricting a full solution satisfies every retained
equation. Both directions still hold after any refinement of the retained
interface. The certificate is never installed in the solver. An exposed
witness such as H in the A, B example above still needs a fresh identity
per use. Even a satisfiable private constraint such as H = ∅ together with
H ∪ {output} = {output} retains full replay under the two-mask rule.

The solver visits retained rows and watchers in the same relative order.
For any label, all constants touching an omitted component agree. If they
exclude the label, the solver seeds their absence before propagation.
A private edge cannot replace that cause. If they require the label, no
absence starts inside the component and the solver rejects on popping a
contradictory constant before following its watchers. Thus removed copies
supply no causal restrictions on retained variables. Original pin bits,
selected causes and use links still come from the existing solver. Work
available for optional detail can change. Exhaustion before a decision
remains a resource failure.

### Ordered omissions and nested occurrences

Each plan saves two sorted slices of original indices in one append-only
buffer, one for saved rows and one for equations. All aliases and uses
share the slices. Replay skips the named indices. Only retained entries
advance physical ordinals. Type allocation order stays unchanged. Replay
checks the retained counts before publishing a use. Transaction rollback
truncates the omission buffer with the other tables.

- `visit` still walks the declaration plan in full. `Mapping::RemovedRow`
  and `Slot::Removed` identify an omitted local slot by its original row.
  `Obligation::replayed` is `None` for an omitted equation. The original
  equation, ordinal, use, declaration and pin remain available. No handle
  stands in for a removed witness. Shared slots still require a reference.
- `trace` takes an ordinal in the immediate declaration. Subtract earlier
  omissions to find a retained target. Inverting the map for a child use
  adds the number of skipped indices preceding the physical rank. A hole
  at ordinal h with k earlier holes precedes rank r when h − k ≤ r.
  Binary search uses this monotone predicate. The two-pass walk can start
  at an omitted equation and continue through retained child replays.
- An omitted child equation has no physical ordinal in the enclosing
  declaration. `nested` reports the exact uses recorded between declaration
  and freeze, in order, and each child's half-open range of parent source
  ordinals. Replace each range with the child view to recover logical
  order. Pair its retained targets with the range in order. Insert omitted
  entries at their child positions. Preserve empty ranges, even multiple
  uses at the same offset. A path of instance IDs plus a local slot or
  ordinal identifies an occurrence without a flattened counter. For
  example, two calls that each omit the same pin yield two distinct
  children at `0..0`. Both point to the leaf plan. Follow one level at a
  time with the same work counter. Expanding every path can be exponential.

The layout requires ordered, non-interleaved allocation for retained slots.
A future rewrite that changes this property needs a different mapping.
The checker still owns lexical resolution and source occurrence roles.
No evaluation, call, operation or failure boundary is removed.

### Bounds and checks

Union by size limits each iterative root search to 16 parent hops. For R
rows allocated in the RHS, T saved types and E declaration equations,
classification adds O((R + T + E) log(R + 2)) time and O(R) temporary
space. Each table entry, scan and inspection spends work. Endpoint visits
include the bounded root searches. Sorted omission queries take at most
18 probes per slot or equation under the graph caps. The same bound
applies to the inverse lookup per trace edge. `nested` prepays one unit
per child. No inspection allocates or recursively expands a plan.

A plan that cannot fit even its worst-case map in the remaining
`MAX_ROWS + MAX_EQUALITIES` index allowance keeps reference replay.
Allocation and work failures propagate through the transaction. Logical
map storage is at most 196,608 four-byte entries. Geometric growth can
retain 1 MiB plus 512 KiB of old capacity during the last resize on the
tested toolchain. On wasm32 the classifier uses 24 bytes per local row
(up to 1.5 MiB). Each binding grew from 108 to 128 bytes, including the
nested use range and three map boundaries. That adds 2.5 MiB at the
binding cap. A declaration mark takes 24 bytes. Each use remains 52 bytes.
The dense replay substitutions still cover the original local intervals.

Against the [independent oracle](../../glia/frontend/tests/scheme_oracle.rs),
four encodings of 1,807 tables matched on 252,844 paired decisions,
including the mandatory roots of 94,780 rejections. Compare graph-specific
IDs by checked occurrence. [Correspondence tests](../../glia/frontend/tests/correspondence.rs)
recover 2⁴⁸ pin occurrences from one physical equation, check the map cap
and compare used and unused hidden conflicts. The unit tests compare live
substitutions, interleaved omissions, alias chains and shadowed bindings.
[Fault injection](../../glia/frontend/tests/conflict_allocation.rs) covered
23 allocation sites and all 228 insufficient work allowances for the mixed
trial, with same-graph retries. [Pin tests](../../glia/frontend/tests/pins.rs)
exercise all three policies for `q h`, `q w`, alternatives and joint restrictions.

Replay from the repository root with the [Cell prerequisites](parser.md#replay).

```sh
cargo fmt --all -- --check
python3 tests/glia/conformance/validate.py
cargo clippy --locked -p glia-frontend -p glia-parser-probe --all-targets -- -D warnings
cargo clippy --locked -p ww --test glia_parser -- -D warnings
cargo test --locked -p glia-frontend -- --include-ignored --nocapture
cargo +nightly-2026-08-30 build --locked -p glia-frontend --lib --target wasm32-wasip3 -Zbuild-std=std,panic_abort
cargo +nightly-2026-08-30 rustc --locked -p glia-frontend --lib --target wasm32-wasip3 -Zbuild-std=std,panic_abort -- -Zprint-type-sizes
make test-glia-parser
wc -c target/glia/parser.wasm
shasum -a 256 target/glia/parser.wasm
```

On ARM64 macOS, 90 native tests, one doctest, 35 structural checks and
70 ordinary Cell cases passed. The probe grew from 218,691 to 244,270
bytes including the new controls. Its SHA-256 was
`31158a4d50fcc52b0a3e6ea0a4075ebbe90a74d6a531e8eff38ca1d2a658baff`.
The mixed Cell case included allocation failure, rollback, stale handle
rejection, retry and a conflict. It charged 260 work units and used at
least 154,199 fuel, 17 pages and 11,959 peak requested bytes.

[Paired measurements](factoring-measurements.md) show savings on the
private chain and additional classification cost on connected graphs.
All five Lincoln chains still reach `RowLimit`. Union identities, exact
small summaries and planning scalability remain separate checkpoints.
Source inference and production qualification remain open.

## Logical joins and physical rows (2c.4)

[Choose the constructor](effects.md#exact-union-identities-2c4) when
combining checked judgments. Keep the returned `JoinOperand` for the next
join. Calling `row()` projects to the physical row. Converting that row back
to an operand loses the direct link to its producer. Use `call_effect`
for the latent row of an instance whose original type node is an arrow.
It identifies that first arrow by instance ID, even after a later merge
changes the representative. It does not resolve a variable to discover
a new arrow or identify subsequent curried stages.

Each recorded `Join` retains ordered operands, the result, origin and the
selected identity if any. An operand identifies a physical row, a previous
join or a call. A join index and transaction stamp distinguish equal spans
and repeated results. `Graph::joins` borrows the direct construction log.
`initializer_joins` selects the interval between a declaration mark and
freeze, including nested declarations and weak initializers. An alias
has no joins of its own. Follow `initializer` for the target.

A generalized use references the original declaration through the existing
binding chain. `Correspondence::joins` visits direct records in order,
with the numbers of earlier nested uses and physical declaration equations.
Use those positions with `nested` and `trace` to interleave calls, joins
and obligations. Follow each child view separately. For example, two
calls with the same input row retain distinct `JoinSource::Call` IDs even
when `Identical` selects one physical result. Repeated paths use the
enclosing instance IDs. The [doubling test](../../glia/frontend/tests/joins.rs)
retains 48 joins for 48 levels of two calls each.

A simplified join creates no frozen row slot and no omission entry. Use
`row_slot` on its surviving result for the physical role. A discarded
empty operand can appear only in the construction log and have no plan
slot. An unreferenced construction does not introduce a fresh variable.
The reference capture walk still reaches the surviving dependency.
An empty constant contributes no variable and repeating a dependency
cannot connect another component. The classifier still processes every
retained union and equation. Local slots freshen once per use. Captures,
weak identities and constants retain their sharing. Factored rows and
equations retain the existing omitted roles. The ordered allocation bases,
substitutions and replay intervals require no new reconstruction.

Each join spends one work unit for validation and recording, plus the
usual unit for a physical union if required. `call_effect` spends one unit.
Each lookup checks a bounded number of handles. Construction uses fallible
vector growth. A declaration records one range in constant time and a use
copies no joins. A visit prepays one unit per direct record and allocates
nothing. Callers must budget any additional traversal of borrowed slices or
nested paths. Rollback truncates the log with the other scheme buffers.
An abandoned occurrence fails validation even if its underlying row is
still live.

The log has the existing `MAX_NODES` bound and reports `SchemeLimit`.
On wasm32 a `JoinOperand` takes 20 bytes and a `Join` takes 84 bytes.
The log can retain 10.5 MiB, with up to 5.25 MiB of old capacity during
the last resize. Each binding grew by eight bytes to 136 bytes, adding
1 MiB at capacity even with raw construction. A mark takes 28 bytes.
Each use remains 52 bytes. The [paired measurements](union-measurements.md)
include these costs. No graph quota changed.

## Connected private witnesses (2c.5a)

[Projection](../../glia/frontend/src/types/schemes/projection.rs) runs
by default after factoring. `Graph::factoring()` selects the 2c.4 policy
and skips projection entirely. See [measurements](projection-measurements.md).

### Eligibility

Use the full exterior scan, resolved type walk, union operand closure
and disconnected-component classifier above. Consider the complete
declaration as one block. Decline projection when factoring already
omitted a row, any equation is an explicit pin, the evaluation row is
nonconstant, or there is no private unknown. A slot captured through
a late refinement or an older equation remains shared. An alias still
inherits its binding's policy. A weak initializer gets no plan.

Limit the candidate to 24 local rows including unused allocations, 24
frozen types and 16 original equations. Count up to three distinct
interface rows by checked handle. Include local unknowns on frozen arrows
and any fixed or captured operands used in the equations or local unions.
Shared expressions are opaque inputs. Decline a local union on a public
arrow. Preserve each exposed local unknown as a fresh slot. Keep every
original row and obligation at the declaration, including unused ones.
Only the representation at subsequent uses changes.

### Exact projection

For each label independently, represent absence by a fact. For a union
`Z = X ∪ Y`, absence of Z forces both X and Y absent. Absence of both
inputs forces Z absent. Encode an equality as `Z = X ∪ X`. These rules
hold for each complete typed label, including labels introduced later.

Start with each nonempty proper subset S of the interface absent.
Propagate until no fact changes. For each additional absent interface
row P, emit the inclusion `P ⊆ ⋃S`. Process subsets before supersets
and skip an implication already covered by a smaller seed for P. The
empty seed forces nothing and the full seed leaves no target.

Every emitted implication follows from the original equations. Conversely,
fix an assignment satisfying the implications and seed all its absent
interface rows. Closure cannot exclude a present interface row. Assign
every unexcluded private row present. The two propagation directions
make every union and equality exact under that assignment. Thus the
assignment extends to a witness. This also covers the two skipped seeds.
Combining these bitwise extensions gives sets. The proof holds for
arbitrary simultaneous valuations of fixed and captured inputs, so it
still holds after substituting their actual values or sharing them.

For example, eliminating H from `A ∪ H = O` and `H ∪ B = B` gives
`A ⊆ O` and `O ⊆ A ∪ B`. The latter follows since H is a subset of B.
Conversely choose `H = O ∖ A`. B can contain other labels. Independent
bounds on A and B would lose the requirement that together they cover O.

Replay each inclusion as `P ∪ Q = Q`, where Q is one port or a union
of two. Decline an empty result, more than two inclusions, or any
increase in row or equality count. There is no search for a smaller
equivalent basis after a decline. At the next freeze the generated
unions and equations enter the same bounded procedure with the wrapper's
own equalities. For the 867-byte chain, both children constrain the same
two wrapper ports. Each child's private choices are independent. The
wrapper again emits two inclusions. No special case examines fixture
names, spans, label text or nesting depth.

### Correspondence and failure

`visit` still enumerates every declaration slot and original equation.
Projected private rows and union expressions report `Removed`. Their
equations have no one-to-one replay target. Only surviving slots advance
the allocation bases. Replay appends the derived unions separately and
checks the combined physical counts. No new handle stands for H.

Use `Correspondence::projections` for the derived equalities in emission
order. A `Derivation` identifies the generating instance, inclusion ordinal
and a 16-bit set of supporting declaration equation ordinals. When
propagation first proves a fact, it combines the premises of the facts
it used and adds the current equality bit. Union definitions are available
in the original row graph. The selected premises suffice for the
implication. They need not be unique or minimal.

Follow each indicated ordinal with `trace`. A projected child has no
inverse ordinal. The trace stops at that edge and `Obligation::derivation`
identifies the child and its premises. An ordinary wrapper that replays a
derived equality copies its derivation. Use `nested` and the enclosing
instance path to distinguish repeated uses, including those outside the
selected support. Inspect only the needed paths with a cumulative work
budget. The solver never expands the logical tree.

The sparse derivation index follows physical equality order. For an
index in the corresponding `constraints()` slice, `Graph::derivation`
and `Transaction::derivation` distinguish inclusions from written
equations. `Transaction::derived_union` marks the generated expression
rows. See [conflict evidence](effects.md#derived-inclusions-2c5a).
Rollback restores both new tables with the existing omission and use
ranges. Checked occurrence IDs reject references to abandoned slots.

### Bounds

At most six seeds each visit at most 40 edges per pass. Each changing
pass adds at least one fact among at most 27 slots. One final pass
establishes closure. Charge the edge table, type and equation scans,
inspections, each seed's scratch and interface, each pass, and installation.
The block uses 688 bytes on wasm32 plus fixed arrays including 27
optional 16-bit supports. No recursive traversal or heap search is
needed. Bound failures return to ordinary replay. Actual allocation
failure or exhausted charged work aborts the transaction.

Each installed summary consumes at least one of the 65,536 saved row
slots. A 36-byte summary therefore costs at most 2.25 MiB in aggregate.
Each physical equality has at most one 16-byte sparse index entry
(2 MiB at the equality cap). Binary search takes at most 18 probes.
The existing aggregate omission bound still applies. Vector growth can
temporarily retain half the final capacity in an old buffer. A binding
grew from 136 to 140 bytes, adding 512 KiB at capacity even without
projection. The store grew by 24 bytes and its rollback mark by eight.
Uses remain 52 bytes and effect rows remain 28 bytes. These are pinned
wasm32 layouts. See the [campaign](projection-measurements.md) for
observed memory, fuel and graph work.

## Ordered covering prefixes (2c.5b.1)

The [default policy](../../glia/frontend/src/types.rs) tries the
[prefix check](../../glia/frontend/src/types/schemes/prefix.rs) after
capture discovery, factoring and unsuccessful projection.
`Graph::summarizing()` stops after projection. Only a function plan can
change. Freeze keeps the original declaration, including obligations in
an unused initializer. The solver checks that declaration at commit.

### Which calls can be omitted?

An *actual* here is a local unknown row allocated before the first
child call. The *formal* is a fresh row of that child. The planner
checks the entire physical plan, including the proposed suffix.

1. Require a fixed evaluation row, no previous omissions and a saved
   local row for every allocation in the declaration. The capture walk
   excludes captured rows from the saved list. This test also rejects
   local constants and unused slots. Every exported local arrow must
   use an actual as its latent row.
2. Require at least two contiguous replays of the same original binding.
   Aliases can differ. Each block contains the child's fresh rows and
   replay equations followed by one or more actual-to-formal equalities.
   Check the allocation bases, equation ranges and final boundary.
3. Require a common fixed empty handle on the right of every pin.
   Each left side must be a binary union. Follow operands in reverse
   allocation order, marking both operands of every forced-empty result.
   Reject unmarked, external or derived unions and external operands.
4. Check every other child equation in order. Both endpoints must be
   unknowns. The left row precedes the right row and the right row
   already has a proof of emptiness. Mark the left row empty. Require
   every child row to have a proof before attaching the actuals.
   Within a child and at its boundary, each right row can have only
   one parent. This gives a forest rooted at earlier rows. Two different
   actuals cannot belong to one child's equality class. Multiple formals
   can refer to one actual.
5. Record the first block boundary at which every actual has a proof.
   Continue checking all remaining blocks. Install omissions only for
   a nonempty, fully checked suffix within the aggregate map cap.
   Otherwise use the existing replay. Exhausted work and failed allocations
   remain transaction errors.

The [348-byte control](../../glia/frontend/tests/fixtures/pin348.glia)
has one leaf pin on A ∪ B ∪ A ∪ B ∪ A. Each wrapper supplies (A,C),
(C,B), (C,A), (B,C), (C,C). The first two calls cover A, B and private C.
The rule uses neither names nor a fixed arity, depth or call count.

### Exactness and causal order

For any label, an empty union excludes the label from each input, and
equality transfers exclusion. The retained prefix therefore forces
every actual empty. Restricting a full solution satisfies the prefix.
Conversely, assign empty sets to all omitted rows. The block checks
exclude any other boundary dependency, so this assignment satisfies
all removed links, unions and pins simultaneously. The same extension
works for later labels. Every retained pin stays in the solver.

[The solver](../../glia/frontend/src/types/effects.rs) records only the
first reason for each exclusion. Three properties preserve that reason
at the surviving boundary.

- A caller can supply an earlier exclusion. Inside a removed child,
  equality can return that exclusion only to the same actual. Upward
  propagation through a union needs both operands already absent.
  Propagating back down cannot exclude a different, still-possible input.
  The child has no positive constant that could itself conflict.
- On the common empty anchor, newest-first watchers enqueue the union
  results in reverse equation order. The LIFO work list drains the
  earliest result and its consequences first. All pin targets are
  private binary results, so enqueueing a later target cannot itself
  settle an actual or a linked unknown. If an earlier result was already
  absent, its inputs either supplied that absence or receive it from the
  earlier proof. The prefix covers every actual before a suffix pin can
  supply a new reason there. Different anchors or direct unknown pins
  do not have this ordering argument.
- Deletion preserves the relative order and distinct identities of all
  surviving equations. The newest causal equality, newest replay and
  selected pin remain independently recoverable. Two causal pin equations
  with identical spans still set `Pin::multiple`. Original operation
  origins, typed labels, prior uses and current triggers survive even
  when optional evidence ends at the mandatory first step.

This argument depends on the solver's scheduling and first-reason rule.
Recheck both before changing either. Keeping calls two and three also
forces A, B and C empty, but moves A's selected replay link from the
left argument to the right. The [counterexample](../../glia/frontend/tests/prefix_oracle.rs)
guards against substituting another cover.

### Correspondence and costs

The last allocated rows occupy the first indices in the reverse row list.
Their equations occupy the final indices in source order. The planner saves
these two slices in the [existing omission map](#ordered-omissions-and-nested-occurrences).
Only retained rows advance fresh allocation ordinals. `visit` still reports
removed rows and original equations, including links and pin bits.
`nested` supplies the child occurrences and their original ranges. Follow
`trace` through the child uses and `joins` for the ordered operand roles.
A path of instance IDs distinguishes repeated occurrences of one leaf.
No expanded history, synthetic endpoint or representative pin is stored.

The existing transaction mark covers the map and all affected uses.
Rollback discards them together. A retried use has a different birth stamp.
The classifier charges one entry step, then prepays the type and child
passes, two passes each over rows and equalities, one scratch entry per
local row and one write per omission. Early rejection needs only the
entry step. Each scratch entry uses two bytes on wasm32. Each installed
omission uses four bytes within the existing aggregate cap. See the
[measured work, storage and remaining limits](prefix-measurements.md).

## Pinned endpoints

Since 2c.5b.2, the default policy tries the [endpoint check](../../glia/frontend/src/types/schemes/endpoint.rs)
after capture discovery, factoring, projection and ordered covering.
`Graph::covering()` stops before the endpoint check.
The original declaration stays in the graph for checking at commit,
even if nobody instantiates the binding.

### Eligibility and replay

Consider a binary result R with a direct explicit purity equation
R = E. E is the last local row, a new fixed empty created by the pin.
R immediately precedes E. The check requires fixed empty evaluation,
at least one frozen arrow and R as the only local latent row exposed
by frozen arrows. It accepts no previous omissions in this plan.

Each input is an older fixed empty or the result of a private child
use. There must be one or two such uses. The same child can occupy
both positions. A child can be called through an alias.

- The child uses account for **every** local row before R, one binary
  result each, and every equation before the final pin, one explicit
  pin each. Check the use bases, intervals, declaration plans and
  actual equation endpoints. Each child result must occur in R.
- Each child has two fixed empty inputs older than its own fixed
  empty pin anchor. That anchor predates the enclosing declaration.
  The child can itself be a certified endpoint. A generated inclusion
  cannot serve as this certificate.
- The frozen list must contain all the nonconstant local rows. Capture
  discovery follows late refinements through older types and both
  operands of captured unions. A captured result therefore fails the
  count check. Extra edges, exported children, unknown inputs and
  unsupported shapes retain ordinary replay.

Keep R and its pin in the plan. Omit the child rows and child equations.
For each use, allocate a **fresh binary** with R's original origin.
Retain each fixed input. Replace each removed input by its first fixed
empty leaf. Replay the original explicit pin against E at its original
site. The two ordered input roles remain distinct even if both now
point to one leaf. No new constant or pin anchor is allocated.

### Joint solutions and first reasons

For each label, every removed child is the union of two empty sets.
It has exactly one value and satisfies its own pin. Restrict any full
solution to the surviving rows. Both inputs to the new binary have
the same values as before. Conversely extend a reduced solution by
assigning empty to each removed child. The private children have no
other edges. Induction through certified child uses gives the same
extension for all descendants. The argument applies independently to
every use, every shared exterior assignment and every future label.
Subsequent equations on surviving rows preserve this equivalence.

The solver seeds **all** absent constants before draining pending rows
in LIFO order. E is newer than every child anchor, fixed input and
replacement leaf. Only processing one of those older seeds could start
an internal upward derivation at R. The solver processes E first and
its equality excludes R. If a caller already excluded R, first-reason
selection retains the caller's cause in both graphs. A downward step
from R can only visit private children or already seeded empties. It
cannot change an exterior reason, trigger a positive operation conflict
or return a new cause to R. Skipping those steps preserves the order
of surviving work, including competing proofs on other uses.

Consequently the same equations contribute to the selected proof in
the same relative order. The newest match, newest replay and selected
pin remain separately identifiable. Distinct causal pins still set
`Pin::multiple`, even at identical spans. Operations retain their
origins and typed labels. The persistent pin participates in each new
label check. Revisit this proof before changing seed order, scheduling
or first-reason selection in [the solver](../../glia/frontend/src/types/effects.rs).
The [three-definition counterexample](../../glia/frontend/tests/endpoint_oracle.rs)
shows why folding R into a constant fails. An initially absent constant
already has a reason and loses both the pin and its replay instance.

### Correspondence and failure

`Transaction::inspect` shows the physical expression.
`Transaction::derived_union` marks the rebuilt binary, including on an
ordinary enclosing replay. `Correspondence::endpoint` reports the
original and fresh result and both ordered substitutions for the use
that performed the rewrite. Each operand records its original handle,
fixed replacement and optional child instance. Follow `nested` through
an ordinary wrapper to the child that introduced the rewrite.

`visit` still reports removed rows and obligations at their original
positions. `row_slot` returns `Slot::Removed` for a removed child.
`trace` maps the retained pin past earlier omissions and follows the
original child use for a skipped pin. Traverse `nested` and `joins`
to recover deeper paths, including empty call ranges and repetitions.
Each path starts at the particular caller. No expanded history is stored.

The plan reuses the four-byte reduction field. A zero-based projection
index fits in 16 bits because each summary owns at least one of the
65,536 frozen row slots. Each removed child costs two omission indices.
The planner charges the guard, scans and writes. Replay charges both
operand lookups. Capacity refusal leaves the plan intact. Work or
allocation failure aborts the transaction. Existing marks restore
omissions, bindings, uses, joins, rows and equations together. Birth
checks reject discarded IDs after retry.

# Bounded reference schemes

Checkpoint 2c.2 of [#866](https://github.com/wetware/ww/issues/866) implements
[freezing and instantiation](../../glia/frontend/src/types/schemes.rs) for
checker-supplied judgments. The engineering base is `20f34220` on
`glia/first-command`, including [checked inspection](https://github.com/wetware/ww/pull/1036).
The reference materializes every use in the [existing graph](effects.md).
The checker still supplies lexical resolution, syntax classification, source
revisions, expression and application judgments, unification and pins.

## Declaration and capture boundary

1. Call `Transaction::declaration` before allocating any local type or row
   for the RHS. Keep ambient inputs outside this boundary. Close nested
   declarations in reverse order. A mark belongs to one transaction.
2. Check the entire RHS, including unused definitions. Call `freeze` with
   its `Judgment` and declaration `Origin`. The caller selects
   `Initializer::Function` only for explicit arguments and function literals.
   Partial applications, effectful initializers and other expressions keep
   a shared monotype. An empty evaluation row alone confers no eligibility.
   Use `alias` directly for a resolved reference. Each alias gets a distinct
   `BindingId`, a pure lookup and a link to its target. It inherits the
   original plan or weak handle without a new generalization pass.
3. For eligible functions, resolve every older type handle **after** checking.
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
Drop or `probe` restores the four scheme buffers alongside the existing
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
rollback. The pinned wasm32 layouts also require 108 bytes per binding,
36 per saved type and 8 per saved row. Together these four buffers can
request 25 MiB at their caps, before resize overlap. A declaration mark takes 20
bytes in the caller. Freeze uses one visit byte per graph type and row,
plus the unifier's iterative traversal stack. Replay reserves 12 bytes per
type and row allocated in the RHS interval, including unused slots and late
captures. At maximum these dense tables need 2.25 MiB. At 2c.2 per-row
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
cargo test --locked -p glia-frontend --test correspondence --test schemes --test scheme_oracle -- --nocapture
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

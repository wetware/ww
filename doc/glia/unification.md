# Bounded first-command unification

Checkpoint 2a of [#866](https://github.com/wetware/ww/issues/866) implements
[value type constraints](../../glia/frontend/src/types.rs). [Checkpoint 2b](effects.md) adds
effect solving to the same transaction. The checker still owns source
inference, generalization and phrase commit policy.
The [frontend contract](frontend-contract.md) specifies those obligations.

## Representation and alternatives

A flat arena stores variables, unit, i32, Byte, Option, binary products
and one arrow per application stage. A `Ty` points into one graph. Compare
resolved roots for shared identity. A successful union can change the root.
Use the original handles for bindings and resolve again after refinement.
A checked transaction stamp rejects discarded handles even after slot reuse.

`Judgment::evaluation` describes evaluating an expression. Each arrow has
its own latent `Row`. The graph owns both type and row identities.
Use the same identity only for the same row. No number means pure by
convention. Unifying two arrows with different rows adds a `RowEquality`
at the supplied span. The graph retains the equation when the arrows
share a representative. Type decomposition can succeed while the
equations are inconsistent. `Transaction::commit` checks all pending
effects before it releases the type trail.

[OCaml's type checker](https://github.com/ocaml/ocaml/blob/trunk/typing/ctype.ml)
uses links and levels. [OCaml's backtracking interface](https://github.com/ocaml/ocaml/blob/trunk/typing/btype.ml)
and [Rust's ena](https://docs.rs/ena/latest/ena/unify/index.html) provide
snapshot and rollback operations. Here one exclusive transaction suffices.
We use rank and a trail directly so every growing buffer can reserve fallibly
and every parent walk can charge work. No path compression writes need undo.

For a phrase refining one existing variable, copying the entire environment
costs space proportional to the session. The trail records one merge.
Persistent tables could help if the checker needs simultaneous branches.
Explicit substitution works for the [small reference](../../glia/frontend/tests/differential.rs).
Copying both occurrences of a shared subtype at each arrow would expand
a depth-60 graph to more than a quintillion leaves.

Later HM inference can quantify resolved variables free in the type and
absent from the environment, freshening only quantified type and row
variables. Retain the handles of monomorphic partial applications across
phrases. Evaluate [level tracking](https://okmij.org/ftp/ML/generalization.html)
when implementing generalization. Levels would require lowering reachable
variables on escape and undoing those writes. Rank serves only union-find.

## Invariants

1. New nodes reference existing handles. Only roots describe types.
   Each distinct merge checks constructor compatibility and enqueues
   corresponding children. Union by rank links roots before processing
   children. Each merge removes a root, even for cyclic equations.
2. After decomposition, corresponding children resolve to the same classes.
   Every changed class remains reachable from the original equation.
   A new cycle must include a changed class. Iterative depth-first traversal
   rejects an edge to an active class and skips finished classes. This
   occurs check runs before returning success. No caller can resolve a
   tentative cycle after an error.
3. Before changing either root, save the losing root identity and the
   winner's rank and shape. A failed operation blocks further operations
   and commit. Dropping an uncommitted transaction restores merges in
   reverse order and truncates nodes and row equations. Cleanup needs no
   allocation or remaining work. Capacities and traversal stamps can
   survive failure. Each scan uses a new epoch.
4. The checker can attach a source span to a constructor mismatch or
   infinite type without printing the graph. `NodeLimit`, `WorkLimit`,
   `Allocation` and `IdentityLimit` indicate implementation limits.
   `InvalidHandle` indicates caller misuse.

## Binary product graphs (2d.6a.1)

`Shape::Pair(left, right)` stores two ordered type handles. For example,
`Pair(i32, unit)` and `Pair(unit, i32)` are distinct. Use `Pair(x, x)` for a
deliberately shared variable. A caller migrating from the old unary
constructor must supply both handles. No implicit equation connects them.

Allocation validates both handles. Unification pushes the right equation
first so the left field is checked first. A mismatch in the right field
rolls back earlier refinements and row equations when the transaction ends.
The occurs check follows both edges. A second edge to a completed class
is sharing. An edge to an active class is a cycle. The two-child stack
bounds already required by arrows still apply. Each pending equation
and traversal uses the existing work budget and fallible buffers.

Both [planners](schemes.md) visit the left child before the right child.
Capture discovery follows both fields, including latent rows under arrows.
Freezing stores both resolved child handles in postorder. Each instance
maps both through one substitution. Equal local roots therefore share
one fresh handle, distinct local roots get different handles and captures
retain their original identity. The same rule applies to latent rows.
Correspondence uses the frozen handles even after later unifications.

The [substitution oracle](../../glia/frontend/tests/differential.rs)
checks 3,600 ordered equations over 60 terms, including 25 products.
Joint refinements detect lost sharing that independent probes can miss.
The [product tests](../../glia/frontend/tests/products.rs) exercise
both planners under all five replay policies. The ordinary Cell probe
freezes, instantiates and unifies a shared graph with 4,096 levels
above a mixed product. Expanding its paths into a tree would duplicate
the leaf 2^4096 times.

The probe charged 77,869 work units. Peak requested memory reached
2,138,984 bytes, with 58 pages and a fuel lower bound of 25,229,263.
The native fault sweep retried 248 allocation failures and 1,391 work
cutoffs at the successful transaction's exact budget. The planner
comparison checked 960 frozen plans including nested replay.

Run `python3 tests/glia/measure.py` and
`python3 tests/glia/measure_retention.py` with the [probe prerequisites](parser.md).
Against the [2d.5 probe](https://github.com/wetware/ww/commit/f7bfb634202cd78a8c60a39591dcff38ce3154cd),
all 494 existing Cell cases kept their outcomes and peak requested bytes.
All 98 graph and 56 retention comparisons kept their work and counters.
Fuel lower bounds changed by 0 to +0.84%. The identity and arithmetic
precedence controls each grew from 17 to 18 pages under both planners.
The shared probe grew from 448,352 to 451,241 bytes, including the new
test. These comparisons do not measure execution of source products.

### Downstream contract for later checkpoints

Checkpoint 2d.6a.1 changed the graph API. [Checkpoint 2d.6a.2](source-analysis.md#ordered-products-2d6a2)
adds source construction and nonexpansive product generalization.
`Analysis::pair` retains both original field expressions,
their judgments, ordered `JoinOperand` occurrences even for equal rows,
and the enclosing judgment and span.

[Checkpoint 2d.6b](source-analysis.md#ordinary-projections-2d6b) preserves
the referenced `BindingId`, use `InstanceId`,
original projection declaration identity and revision, selected field,
alias correspondence and use span. `Analysis::stages` remains authoritative
for application effects. Selecting a function preserves its latent row
without invoking the function.

Source binding lookup rejects external identities. `Analysis::ordinary`
identifies all five bootstrap declarations. `Analysis::projection` also
exposes the selected field for either projection. The
[checked IR guard](../../glia/frontend/src/ir/build.rs) checks each
reference and immediate alias target before source-local indexing.
An external declaration requires an exact registered `BindingId` and
matching graph origin. The guard returns `Unsupported` even for an unused
`let pick = Pair::first`. A stale ID, mismatched origin or unexplained
missing source fact yields `InconsistentAnalysis`.

## Checkpoint 2a qualification limits

These layouts and measurements describe the original type-only probe.
Use the [joint budget](effects.md#resource-bounds) for the current graph.

Use the [parser probe's memory profile](parser.md). Allow 131,072 nodes
(N), about twice the source token limit. At this size the five buffers
fit within the proposed 32 MiB for later work. Doubling N would exceed
that allowance. This is a graph budget across commits. A session will
need a lifetime policy. No source depth limit follows from these trials.

| Pinned wasm32 buffer | Maximum slots | Bytes per slot | MiB |
|---|---:|---:|---:|
| Nodes | N | 48 | 6 |
| Undo records | N | 44 | 5.5 |
| Row equations | N | 16 | 2 |
| Pending type equations | N | 16 | 2 |
| Traversal stack | 2N | 12 | 3 |

Each merge can add one undo record and one row equation. At most N−1
merges survive across transactions. A pending equation can add two after
popping one, only for a distinct merge. A first visit can push an exit
and two children. The scan runs only after a merge, so
at most N−1 classes can each increase stack length by two. Starting
with one entry gives at most 2N−1 slots.

Single pushes on the pinned Rust vectors double capacity after the initial
allocation. At most one buffer grows at a time. Include up to 3 MiB for
its old storage, giving 21.5 MiB of requested payload. This excludes
allocator overhead, fragmentation, and other compiler data. Recheck
layouts and growth when changing toolchains.

Charge one unit per allocation attempt, node inspected during find and
DFS exit. Each equation and entry visit requires at least one find step.
Rank limits a path to 17 links. Decomposition and cycle detection each
take O(N log N) work at worst per unification. Repeated scans can be
quadratic or worse across a batch. All calls share the caller's work
allowance. Rollback takes at most one constant-size undo per merge.
The probe grants 2,097,152 units per transaction, just over twice the
largest observed charge, and deliberately cuts one scan short. This
is a test allowance. Production grants need whole-checker measurements.

## Checkpoint 2a ordinary Cell results and replay

The [guest](../../tests/glia/parser/src/types.rs) runs in the existing
[parser harness](../../tests/glia_parser.rs) on ARM64 macOS. The combined
component measured 164,046 bytes. All 32 parser controls and six type
cases passed. Each case checks return to baseline live requested bytes.
The cycle and exhaustion cases retry against committed variables.

| Case | Charged work including setup and retry | Fuel lower bound | Pages | Peak requested bytes |
|---|---:|---:|---:|---:|
| Staged application | 26 | 85,567 | 17 | 9,030 |
| Long alias sequence | 917,497 | 237,604,287 | 268 | 14,950,519 |
| Two 65,535-arrow chains | 786,427 | 212,929,057 | 253 | 13,639,684 |
| Two shared arrow graphs | 655,357 | 208,341,712 | 253 | 13,639,686 |
| Indirect cycle through 131,070 arrows | 262,150 | 116,628,450 | 257 | 11,018,485 |
| Work exhaustion during cycle check | 196,613 | 78,944,601 | 209 | 9,445,383 |

Pages measure linear memory after the case. Fuel covers the entire probe,
including I/O and parser reuse. Logical charges exclude allocator copies
and cleanup. The measurements establish neither worst-case fuel nor
simultaneous parser and checker memory. Hard OOM, traps and interruption
can terminate a Cell before cleanup.

Follow [parser replay](parser.md#replay) including the opt-in Cell suite.
The same commands run native boundary tests, differential checks and
the six type cases plus the current effect cases. Use the layout command there for the buffer sizes.

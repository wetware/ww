# Bounded first-command unification

Checkpoint 2a of [#866](https://github.com/wetware/ww/issues/866) implements
[value type constraints](../../glia/frontend/src/types.rs). [Checkpoint 2b](effects.md) adds
effect solving to the same transaction. The checker still owns source
inference, generalization and phrase commit policy.
The [frontend contract](frontend-contract.md) specifies those obligations.

## Representation and alternatives

A flat arena stores variables, unit, i32, Byte, Option, homogeneous Pair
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

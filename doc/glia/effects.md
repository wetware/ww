# Bounded first-command effect constraints

Checkpoint 2b of [#866](https://github.com/wetware/ww/issues/866) adds
[effect constraints](../../glia/frontend/src/types/effects.rs) to the
[type transaction](../../glia/frontend/src/types.rs). The caller supplies
judgments, equations and origins. This checkpoint does not infer a source
expression or implement a persistent environment.

## Retained equations

`Graph` stores four kinds of row. An unknown denotes an independent set
variable. A fixed row denotes exactly its labels, including the empty set
for purity. A binary union denotes the set union of two earlier rows.
A difference denotes its first operand minus its fixed second operand.
Repetitions have no multiplicity. A `RowEquality` can relate any two rows,
including a variable and a union containing that variable.

The graph interns ordinary labels by name and optional argument.
For aborts, `Transaction::aborts` interns an `AbortId` containing the
defining `DeclarationId`. The caller supplies the declaration key.
The first spelling supplies diagnostic text only. Scheme imports preserve
the key when remapping label bits and diagnostic sites. Neither an ordinary
label nor a different declaration can match by spelling. The primitive
contract checker rejects nominal labels.

`Transaction::failures` takes compiler-owned `FailureId` values. Each
`FailureId::Numeric` identifies one `NumericFailure` alternative with
a unit payload. `Label::exit_id` distinguishes those alternatives from
`ExitId::Abort` and returns `None` for ordinary labels. For example, a
fixed mask for division by zero leaves overflow and any user aborts
in the protected row. A textual `fail(Overflow)` cannot select the
numeric key. Numeric diagnostic names use static strings. Both keys
survive scheme import and conflict reporting.

For each
selected [prelude declaration](frontend-contract.md#first-command-grammar-866),
`Transaction::declared` imports the parsed `Operation::effects`. The byte
profile uses `input`, `output`, `suspend`, `fail(ReadError)` and
`fail(WriteError)`. The digit fixtures declare just input or output.
`concrete` accepts the same label pairs from other constraints. A graph
owns its vocabulary across commits. A new label gets its own bit. Prior
fixed rows exclude that bit. Prior unknowns remain subject to all
retained equations. A limit error aborts the transaction before any label
could be dropped.

`Judgment::evaluation` describes evaluating a value. Each `Shape::Arrow`
has a separate latent row. Structural unification equates corresponding
latent rows exactly, even after the arrows acquire a common representative.
The caller combines evaluation and latent effects at each application
stage according to the [language judgments](README.md#types-and-effects).
`pure` adds equality to an empty fixed row. If `r = a ∪ b` and `r = {}`
commit, a later output requirement on either operand fails.

For `a ∪ b = {output}`, either callback can be pure if the other writes.
Both can also write. Persisting the greatest satisfying assignment would
force both to write. Persisting only a satisfiability verdict would admit
two pure callbacks. The graph retains the equation and discards all
temporary assignments.

## Fixed-set discharge

`Transaction::discharge(input, handled, site)` creates one row and no
equality. The caller supplies the protected evaluation and a fixed set of
labels. The caller must join handler arms and any evaluation outside the
handler separately. This graph operation supplies no source declarations,
runtime handlers or grants.

For each handled label the solver excludes the result unconditionally
(`Reason::Discharge`). For every other label the input and result have
equal membership. The solver propagates absence in either direction
(`Reason::Forwarded`). These rules also apply to labels interned later.
The equation `output ∪ handled = input ∪ handled` alone would admit a
spurious handled effect even for an empty input.

Scheme replay maps the input and shares the fixed set in the same graph.
Imports rebuild both operands in the destination vocabulary. A constraint
on a difference or union can restrict a captured input even when the
exported type omits the expression. Each shared equality pass marks such
dependencies in allocation order and charges one step per source row.
Plans with local differences use full replay because existing reductions
assume unions.

For recursive groups the least solution includes a leaf's label if any
path from the body reaches that leaf without handling the label. Traversal
accumulates excluded labels along a path and intersects exclusions when
paths meet. Each local row expands at most 33 times per body, once initially
and once per newly visible bit. A symbolic leaf retains its exclusions
when later phases introduce labels. The ordinary row and work limits apply.

## Inspecting retained expressions (2c.1)

For `r = union(a, b)` constrained to `{output}`, the equality lists
only `r` and the fixed row. The [scheme checker](schemes.md) needs both operands to
preserve sharing when it generalizes or instantiates a type.
`Transaction::inspect` returns one `RowExpr` layer. Unknowns have no
stored origin. Fixed sets borrow their origin and yield borrowed
`Label` values, including typed arguments, in unspecified order. An
empty iterator denotes purity. Unions and differences borrow their origin and return
both original `Row` handles, even when the handles are identical.

Inspection checks the slot and birth stamp for committed and tentative
rows. Each operand takes its stamp from its own row. A binary expression can outlive
neither operand. Inspection changes no constraints or assignments. It
charges one unit per call and prepays one per distinct fixed label,
even if iteration stops early. Invalid handles and work exhaustion
block commit through the same transaction failure path as allocation.
Inspection takes constant space and time, plus constant time per label
consumed. It allocates nothing and adds no persistent storage. Callers
must bound their own traversal work and scratch.

## Consistency and rollback

At `commit` or `probe`, check the whole graph if the transaction added any
nontrivial equality. Fresh expressions alone always extend an earlier
solution. With no labels, setting every variable empty witnesses consistency.
A label absent from all constants can likewise be absent everywhere.
When new equalities introduce labels, check every interned label, including
labels from earlier transactions.

For each label independently, start with membership possible everywhere.
Seed the worklist with fixed rows that exclude the label. Propagate absence
across equality in both directions. An absent union result excludes the
label from both inputs. Two absent inputs exclude it from the result.
Each row enters the worklist at most once per label, including on cycles.
A fixed row that requires an excluded label proves a contradiction.

Each exclusion holds in every solution. At quiescence, giving every
remaining row the label satisfies both directions of every union and
equality, and agrees with every fixed row. Combining the columns therefore
witnesses consistency. Each difference contributes either a fixed absence
or an equality in that column.
It establishes no least recursive effect or polymorphic scheme.

`Ty` and `Row` each carry a slot and a checked transaction birth stamp.
One atomic counter supplies stamps across graphs in the compiler instance.
Exhaustion returns `IdentityLimit`. Arrow allocation and effect operations
validate handles before storing references. Internal union operands need
only indices because their rows outlive the union. Dropping an uncommitted
transaction reverses type merges and truncates types, equalities, rows
and labels to their starting lengths. Reusing a discarded slot cannot
validate its old handle. Rollback allocates nothing.

A failed operation blocks commit. Only after consistency succeeds does
commit discard the trail and advance all saved lengths. No fallible step
remains between the two decisions. A probe runs the same check and always
rolls back. Both borrow the caller's remaining work counter. Failed
attempts, abandoned transactions and successful probes never refund work.

## Conflict evidence

An `Origin` pairs a caller-assigned source revision ID with a half-open
byte span. A bare span selects source 0. Origins never affect membership.

### Mandatory rejection evidence (2c.2a)

For each first exclusion the solver tracks three independent equality
indices in the selected derivation. They identify the latest equality,
the latest replayed equality and the latest explicit purity requirement.
A union that needs two exclusions combines both causes. The solver takes
each maximum independently. An absent union propagates its cause to both
operands. These records do not affect propagation order or membership.

`Transaction::pure` marks its equation as an explicit pin. Use `equal`
with an empty constant for inferred emptiness. One bit per equality
survives [scheme replay](schemes.md). Rollback truncates the bit table
and each new equality overwrites its bit, including in a reused word.

`Error::Conflict` owns the exact typed label, the requiring constant's
operation site (`required`) and the newest causal equality's site
(`primary`, the use site for a replay). Since the old graph was consistent,
at least one such equality belongs to the new batch. The caller supplies
the operation and match origins and retains the source revisions.

The first absence step is mandatory. Its `replay` identifies the latest
causal replay. `Conflict::pin()` reads the independently selected pin
from that same step, even if the bounded walk never reaches the pin.
For a replayed pin, the owned record includes the original span, binding,
declaration and instance IDs and their sites. IDs identify occurrences
after rollback without requiring a live graph lookup. `Pin::multiple`
indicates distinct pin equations in this derivation. Two branches using
one pin count once. When either of two pins suffices, the selected proof
may use only one. A false flag makes no claim of uniqueness.

Before propagation, the solver reserves the maximum label text and one
step alongside its three scratch buffers. A vocabulary with any nominal
label requires one extra work unit and a reserved identity slot.
Insufficient work or capacity
stops admission with `WorkLimit` or `Allocation`. The prepaid conflicting
pop covers copying the label, sites and first step. No fallible operation
remains on the path to the mandatory verdict.

The remaining steps give optional detail in preorder. `Fixed` has no
premises, `Equality` and `AbsentResult` have one, and `BothAbsent` has two.
A 17-entry iterative stack suffices. Each additional step costs one unit
before attempting growth. Exhausted work, failed growth or a pending step
beyond the 16-step cap sets `truncated` and returns the original conflict.

## Resource bounds

Use the [parser probe profile](parser.md#operating-envelope) unchanged.
The following bounds use the pinned wasm32 layouts. N = 131,072 type nodes
and E = 131,072 equalities. R = 65,536 effect rows is close to the parser
token budget. These are aggregate graph limits across commits. Doubling R
or E would exceed the 32 MiB planning allowance for later passes under
this calculation.

| Buffer | Maximum entries | Bytes each | MiB |
|---|---:|---:|---:|
| Type nodes | N | 56 | 7 |
| Type undo records | N | 48 | 6 |
| Pending type equations | N | 16 | 2 |
| Type traversal stack | 2N | 12 | 3 |
| Rows including binary operands | R | 28 | 1.75 |
| Exact equalities | E | 28 | 3.5 |
| Explicit pin bits | E / 64 | 8 | 0.015625 |
| Per-row solver state | R | 28 | 1.75 |
| Worklist | R | 4 | 0.25 |
| Reverse links | 2(R + E) | 16 | 6 |

The table totals 31.265625 MiB before scheme storage. The [type bounds](unification.md#checkpoint-2a-qualification-limits)
still apply to the number of undo records and stack entries. During
construction the first seven buffers can overlap one old allocation of
at most 3.5 MiB. Solver scratch exists only after growth stops and
reserves its three buffers once. Single pushes use the pinned Rust vector
growth policy. A 32-bit mask admits 32 distinct labels. Each owns a
20-byte header and at most 256 bytes of identifier text including the
argument. A nominal label adds a separately allocated 16-byte identity.
A graph containing nominal labels also reserves one 16-byte identity
for conflict evidence before propagation. With [projection evidence](#derived-inclusions-2c5a) the mandatory
label and first step reserve 256 + 208 bytes. At most 16 steps occupy
3,328 bytes, plus up to 1,664 bytes of old storage
during growth. Rollback may retain the 16 KiB pin table capacity. The
additional four bytes per solver row cost at most 256 KiB during solving.
The solver releases its scratch on return. A returned conflict keeps its
own label and proof buffers until the caller drops it. Recheck layouts
and growth after toolchain changes. Allocator metadata, fragmentation,
retained diagnostics and the rest of the compiler require separate space.

Charge the [type operations](unification.md) plus each row allocation,
equality attempt, input label and bounded interner comparison. With r rows,
e equalities and l labels, precharge r + e + 2 for adjacency construction,
the bounded vocabulary scan and ordinary evidence reservation. Add one
unit for the identity slot if needed, then r for each label initialization. Charge each worklist pop, link visit
and additional explanation step. Each union, difference or equality creates two
reverse links. Charge one extra step per difference per label to read the
fixed mask during initialization. The hard caps bound index conversions and twice the sum
of counts by 393,216. Work is O((1 + l)(r + e)) per solve, with O(r + e)
scratch. Repeated commits can be quadratic in aggregate. The work counter
also bounds retries. Charges cover constant-size undo per merge and flat
cleanup through the original insertions. They do not measure allocator
copies or translate directly into fuel.

Rebuilding the worklist avoids trailing incremental propagation state.
For 32 probes against a 2,048-link chain with five labels, recomputation
fit the existing test allowance. Reconsider incremental maintenance if
representative checker workloads exhaust the allowance on repeated scans.

`RowLimit`, `EqualityLimit`, `LabelLimit`, `LabelSizeLimit`, `NodeLimit`,
`IdentityLimit` and `WorkLimit` classify implementation limits. Fallible
reservations report `Allocation`. `InvalidHandle` identifies caller misuse.
Hard OOM, fuel interruption or a host trap can terminate the Cell without
a diagnostic or cleanup.

## Verification and replay

The [independent oracle](../../glia/frontend/tests/effect_oracle.rs)
evaluates both sides directly as sets over all 64 assignments of two
labels to three variables. It checks one directed system and 255 generated
systems (xorshift32 seed 866), five incremental additions each. It probes
all assignments after every decision, including rejections. Of 1,280
additions, 963 passed and 317 failed. Of 81,920 probes, 27,858 passed
and 54,062 failed. There were no differences to minimize. The existing
[Fast Rust selection](../../scripts/test_fast_rust.sh) runs the oracle.
[Focused tests](../../glia/frontend/tests/effects.rs) also exercise all
32 bit positions, each work cutoff on a joint refinement, stale handles,
truncation and the label, row and equality caps.

Run from the repository root with the [parser prerequisites](parser.md#replay).
The recorded base is `8e8adb075cdbf62012e128abd71cc76075ed5a91` on macOS
ARM64, Rust and Cargo 1.99.1, guest nightly `fd7ed57df`, WASI SDK 34.0
and wasm-tools 1.258.0.

```sh
cargo fmt --all -- --check
python3 tests/glia/conformance/validate.py
cargo clippy --locked -p glia-frontend -p glia-parser-probe --all-targets -- -D warnings
cargo clippy --locked -p ww --test glia_parser -- -D warnings
cargo test --locked -p glia-frontend -- --include-ignored
cargo +nightly-2026-08-30 build --locked -p glia-frontend --lib --target wasm32-wasip3 -Zbuild-std=std,panic_abort
cargo +nightly-2026-08-30 rustc --locked -p glia-frontend --lib --target wasm32-wasip3 -Zbuild-std=std,panic_abort -- -Zprint-type-sizes
make test-glia-parser
shasum -a 256 target/glia/parser.wasm
```

Local replay passed 56 native tests, one doctest, the Wasm library build
and 35 structural fixtures. The [ordinary Cell harness](../../tests/glia_parser.rs)
passed 32 parser, six type and eight [effect cases](../../tests/glia/parser/src/effects.rs).
The 188,998-byte qualification component had SHA-256
`2d130fe2697628b5c1a40cd0a75975a1dc8c7ed26b1117cd3cdede1029a99bea`.
The parser peak remained 167 pages and 7,512,222 requested bytes.

| Case | Charged work | Fuel lower bound | Pages | Peak requested bytes |
|---|---:|---:|---:|---:|
| stages | 30 | 90,070 | 17 | 9,270 |
| aliases | 917,499 | 294,884,854 | 305 | 16,785,639 |
| deep | 851,964 | 288,168,001 | 289 | 15,736,948 |
| shared | 720,894 | 275,323,246 | 289 | 15,736,950 |
| cycle | 262,152 | 152,414,805 | 241 | 12,067,189 |
| exhaust | 196,615 | 111,781,612 | 241 | 11,018,359 |
| combined | 1,703,923 | 482,890,383 | 465 | 26,746,974 |
| wide | 851,958 | 203,071,366 | 174 | 9,707,738 |
| repeated | 1,501,398 | 185,664,434 | 24 | 427,802 |
| chain | 1,114,107 | 176,736,941 | 174 | 9,708,161 |
| conflict | 917,511 | 148,693,647 | 174 | 9,708,468 |
| work | 786,425 | 129,986,769 | 174 | 9,708,042 |
| storage | 524,288 | 94,487,532 | 174 | 9,707,985 |
| allocation | 655,356 | 94,487,768 | 174 | 9,707,988 |

`combined` fills all three graph quotas with the type trail live during
effect solving. `wide` shares two independent operands among 65,532 unions
and separately probes each for purity. `chain` commits purity through
65,532 equalities and rejects a later output. The last four cases reject
a tentative type merge and purity pin with `Conflict`, `WorkLimit`,
`RowLimit` or an injected scratch reservation failure. Each then resolves
the old type variable and commits output in the same graph.

Work includes setup and retries. The effect cases use 2,097,152 units
each with a smaller allowance for the forced cutoff. Fuel covers a whole
probe under the existing two billion unit grant. Pages measure linear
memory before parser reuse. Every case verifies return to baseline live
requested bytes. These observations establish neither worst-case fuel
nor simultaneous parser, checker and lowering costs.

### Checkpoint 2c.1 replay

Repeat the commands above from the 2c.1 revision (base `01922183`).
The native effects suite traverses 21,845 diamonds with an explicit
stack and a visited set keyed by `Row`. Each of 65,536 distinct rows
costs one inspection. Each union adds two stack entries at most once.
The suite also probes all four assignments to the two operands of
`a ∪ b = {output}` after inspection. Only two empty operands conflict.

All 59 native tests, one doctest, 35 structural fixtures and 47 Cell
cases passed. The new `inspect` Cell case follows identical operands
once per union with constant scratch. After a 1,024-step cutoff blocked
commit, a fresh transaction inspected all 65,534 reachable rows.
Including setup and retry, the case charged 132,097 units, used at least
50,190,622 fuel and reached 73 pages and 2,761,021 peak requested bytes.
The qualification component grew by 2,364 bytes to 191,362 bytes
(SHA-256 `05644696b302e2f00f8e0fb4348814d20f2434b4495268f4b1a69ebbdaf8ef10`).
The combined case still reached 465 pages and 26,746,974 requested bytes.

### Checkpoint 2c.2a replay

The base is `aaa1bd2b` on `glia/first-command`, the merge of
[reference schemes](https://github.com/wetware/ww/pull/1039). Run the
verification commands above. To print the first decisive budgets and
allocation cutoffs separately, run

```sh
cargo test --locked -p glia-frontend --test pins --test conflict_allocation -- --nocapture
```

The [pin controls](../../glia/frontend/tests/pins.rs) construct judgments
for a writer `w`, a wrapper `h` that calls `w`, a pinned function `p`
and a monomorphic partial application `q = p ()`. The tests sweep budgets
through the first rejection and one unit beyond. Each trial starts from
the same committed graph. The direct call includes the unused wrapper.

| Call | First rejection before | First rejection after | Pin at first rejection before → after |
|---|---:|---:|---|
| `q w` | 43 | 45 | yes → yes |
| `q h` | 54 | 56 | no → yes |
| `q h` with 24 extra links | 366 | 368 | no → yes |

Before the correction, the short wrapper exposed the pin at 55 units.
With 24 links the 16-step prefix missed it even at 100,000 units. The
corrected root identifies the use of `p` independently of the replay of
`w ()` in `h`. The tests also cover aliases, competing pins, a maximum
typed label, stale identities, retries and evidence after graph destruction.

The [allocation test](../../glia/frontend/tests/conflict_allocation.rs)
injects one failure at each commit request on the test thread. On the base,
failure at request seven replaced a known conflict with `Allocation` after
eight steps. Now the first five requests fund admission. Failures at
requests six through eight preserve `Conflict` with 1, 4 and 8 steps
respectively on the pinned native toolchain.

On ARM64 macOS, 77 native tests, one doctest, 35 structural fixtures and
48 ordinary Cell cases passed. The [Cell probe](../../tests/glia/parser/src/effects.rs)
checks a pin beyond the proof prefix, admission failure, rollback and retry.
The component grew from 207,215 to 208,650 bytes, SHA-256
`09f943a6b67b60315a485d6ccacd8f8b65272f7b92348fd1ee72df4ba562b403`.

| Case | Charged work | Fuel lower bound | Pages | Peak requested bytes |
|---|---:|---:|---:|---:|
| combined | 1,703,925 | 539,706,979 | 469 | 27,025,942 |
| conflict | 917,517 | 172,947,398 | 202 | 9,983,086 |
| allocation | 655,362 | 99,142,415 | 202 | 9,978,760 |
| scheme | 507,998 | 141,175,733 | 118 | 5,253,556 |

The combined peak increased by 278,968 requested bytes over 2c.2.
These controls cover graph operations and recoverable failures. Integrated
inference, whole-compiler resource accounting, diagnostic guarantees under
interruption and production P3 Cell qualification remain open.

## Exact union identities (2c.4)

This checkpoint starts at [`de682e73`](https://github.com/wetware/ww/commit/de682e7309abcc2b4ce154d4751057dd8422d828),
the merge of [2c.3](https://github.com/wetware/ww/pull/1056).
[Integration Fast CI passed](https://github.com/wetware/ww/actions/runs/50307408371).
See [measurements for all four configurations](union-measurements.md)
and [scheme correspondence](schemes.md#logical-joins-and-physical-rows-2c4).

### Construction boundary

[Scheme replay](schemes.md) defaults to factoring, bounded projection,
[ordered covering prefixes](schemes.md#ordered-covering-prefixes-2c5b1)
and [certified pinned endpoints](schemes.md#pinned-endpoints).
`Graph::covering()` stops before endpoint rewriting. Use
`Correspondence::endpoint` for the original operand roles.
The caller still selects the union constructor. I recommend using
[`Transaction::join`](../../glia/frontend/src/types/schemes/joins.rs)
by default for accumulating already checked effects when the caller
can preserve the source occurrences separately. Keep the existing
`Transaction::union` wherever the caller requires a binary expression.
`Graph::reference()` with `union` gives the original unsimplified full replay.

| Constructor | Use | Physical result |
|---|---|---|
| `union` | Exact inspection, reference construction and replay | New binary row |
| `join` | Combine checked effects and record ordered occurrences | Selected operand or new binary row |
| `join_constraint` | Record both operands and keep an explicit equation or pin endpoint | New binary row |

Check both occurrence identities and both row handles before selecting an
operand. Check fixed empty on the left first, then on the right, then
equal row handles including their birth stamps. For two empty operands
the right handle wins. Each success counts once. No assignment, pin,
ordinary equation, name, span or comparison of nonempty masks establishes
one of these identities.

For any assignment of sets to the unknowns and any label, the union bit
equals the disjunction of its operand bits. False is neutral on either
side and a bit disjoined with itself is unchanged. This holds for future
labels, arbitrary correlations and all later refinements. Substituting
the surviving handle before freezing therefore preserves joint membership.
A raw binary row still has both ordered operands through `inspect`.
Inspecting `join(...).row()` describes the selected physical expression.
Use the separate join record to inspect the construction.

The caller must check both operands in source order before joining.
A join neither invokes a function nor executes an operation. Check each
application stage separately. Keep its occurrence, arguments, handlers,
failure boundaries and evaluation order even if two applications return
the same physical effect row. Distinct calls can select the same fixed
input row. Distinct fixed operations with identical labels still require
a binary row. The checker still owns source occurrences, including stages
outside the single-arrow call helper. There is no source inference or
operation lowering here.

### When to retain the binary expression

A different propagation graph can select a different proof. Keep
`join_constraint` for the final join of an explicit purity requirement
or equality. Also retain intermediate binary expressions when a caller
depends on the exact diagnostic path or cannot establish that folding
preserves the required evidence. The choice is made at construction.
Projecting to `Row` does not carry an occurrence into a later constraint.
In particular, an equality between the same two physical handles would
be skipped by the existing equality recorder.

The [pin counterexample](../../glia/frontend/tests/joins.rs) distinguishes
this policy from folding every union. If a pinned result collapses to a
fixed empty row, the solver seeds absence from that constant. A later
input requirement can then reject without the selected pin or instance.
Keeping the endpoint preserves both. Applying the identities inside
`union` itself would also break its inspection contract. Simplifying at
replay would require a new substitution map and would still pay for
the original rows. Reconsider broader use only with evidence that the
selected causes and occurrence mappings survive those changes.

[Four scheme configurations](../../glia/frontend/tests/scheme_oracle.rs)
agree on 252,844 decisions including 94,780 mandatory rejection roots.
The [two-label oracle](../../glia/frontend/tests/effect_oracle.rs)
checks 1,280 additions and 81,920 assignment probes. The reference and
`join_constraint` agree on all 54,379 rejected cases, including label,
current match and required operation. A separate negative control folds
directly inside these equation premises. Membership still agrees but
861 selected matches and 2,091 required origins change. The oracle checks
each selected positive site independently by relaxing all other positive
sites for that label. A separate two-use control shows that when both
uses violate the same relation, either use can provide a causal match.
These controls do not establish identical evidence for arbitrary folding.

The solver and mandatory evidence reservations are unchanged. Folding
can shorten an optional proof or replace a union step with an equality
step. [Pin regressions](../../glia/frontend/tests/pins.rs) cover `q h`,
`q w`, aliases, long paths, joint and alternative pins. [Allocation
tests](../../glia/frontend/tests/conflict_allocation.rs) cover the mandatory
root, optional growth and failure to save a join after row construction.

## Derived inclusions (2c.5a)

[Bounded projection](schemes.md#connected-private-witnesses-2c5a)
can replace a replay block with inclusions. A generated equality or
union carries the origin of the highest numbered equation in its
selected support. That site identifies a contributing premise. It
does not assert that the source wrote the generated expression.

`ReplayEvidence::derivation` records the generating instance, inclusion
ordinal and all immediate supporting equation ordinals. The enclosing
replay still owns the binding, original declaration and use sites.
`Step::derived` distinguishes generated steps, including union steps
that have no equality of their own. `required` still names a real
fixed operation. The solver copies the typed label, current site,
selected replay and explicit pin before optional explanation growth.
The first step grew from 184 to 208 bytes on wasm32. The solver keeps
the same work and evidence limits.

A rolled-back use leaves owned sites and descriptive occurrence IDs.
It cannot provide a live correspondence view after rollback. For
committed declarations, follow the premise mask through the original
plan. Alternative valid proofs can select different premises. The
solver never tries to reconstruct a complete proof tree on rejection.

[Allocation controls](../../glia/frontend/tests/conflict_allocation.rs)
exercise the first decisive budget and failed optional growth after a
prior pin on A and a current match on B. [Correspondence controls](../../glia/frontend/tests/projection.rs)
also cover a pinned wrapper around a projected child and a conflicting
unused declaration over a weak alias.

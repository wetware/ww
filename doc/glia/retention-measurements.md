# Retention strategy and capture discovery (2d.4a)

**Keep conservative retention as the default.** Compiler qualification can
select [closed first-order retention](source-analysis.md#closed-first-order-groups-2d4a)
independently of capture planning. There is no user-facing switch or automatic
retry. The following experiments used a separate build of
[`2c9c1450`](https://github.com/wetware/ww/commit/2c9c145078f6e3dce593156215829e8c1a3607ff).
The synthetic workloads deliberately concentrate on failure boundaries.
They cannot establish how frequently a trigger would help real programs.

## Why the library control exhausted work

The [library control](../../tests/glia/retention_cases.rs) interleaves
`let id0 x = x` and `let use0 x !pure = id0 x`, then repeats with fresh names.
Each pin adds an equality before freezing. [Guarded planning](planning-measurements.md#planning-and-fallback)
therefore falls back to full capture discovery for every annotated caller.

With 512 pairs, **2,050,151 of 2,097,152 work units (97.76%) went to
planner fallback** under conservative retention. The final debit occurred
during row scratch initialization at `use375`. Across all discovery, older
type walks cost 1,404,750 units and scratch initialization cost 638,653.
Those costs overlap fallback. Lexical lookup cost 4,026, connectivity zero
and replay 1,504. The partial graph held 1,129 rows and 376 equalities.
The checker never reached the solver. Successful smaller controls have no
positive labels and take the solver's early return.

Each pair adds three physical rows. Discovery for completed caller i,
counting from one, cost 29i + 7 units. Summing that recurrence predicts
3,812,096 units at 512 for fallback alone. This is an extrapolation.
Selective retention spent 65,525 units on classification, folded no joins
and exhausted work at `use369`. Removing calls from the pinned bodies still
exhausted work. Moving all providers before callers increased lookup cost
to 452,929 units before cutoff. Declaration order matters.

The [64 native runs](retention-library.csv) cover both planners and both
retention policies at 64, 128, 256 and 512 pairs. `plain` omits annotations,
`terminal` pins the identity body without a call and `far` moves the providers.
Work deltas include the last partial charge. Replay is part of instantiation.
Discovery is part of planning, which is part of freezing. Instrumented and
unmodified builds matched on outcomes, total work and successful plan counters.

## Automatic selection experiment

The [paired observations](retention-experiments.csv) cover 217 inputs in
five modes. Each native check had a matching fresh ordinary P3 Cell.
The experiment used guarded planning and default replay. Every selective
attempt still required the complete closure proof before the first fold.
Unannotated files skipped classification. The thresholds tested two
different signals. Neither threshold is a production recommendation.

| Mode | Decision | Successes | Recovered vs A | Lost vs A | RowLimit | WorkLimit |
|---|---|---:|---:|---:|---:|---:|
| A | Conservative throughout | 116 | — | — | 55 | 4 |
| B | Selective throughout | 141 | 31 | 6 | 15 | 9 |
| C | Retry once with B after annotated A reaches RowLimit | 137 | 21 | 0 | 15 | 13 |
| D1 | Choose B before checking at 128 candidate applications | 135 | 25 | 6 | 21 | 9 |
| D2 | Restart once with B at 4,096 live rows | 140 | 24 | 0 | 15 | 10 |

Each alternative also reached eight conflicts and two unresolved names
where A ran out of resources. All 245 native semantic error records agreed
for the same input after normalizing transaction births. These included
competing writers, prior constraints and five inputs with pin multiplicity.
Native and Cell outcomes, first and last row counts, decisions and work
matched. All 89 successful restarts completed at their exact cumulative
work debit and exhausted work with one unit less.

On 35 purity commands, median work and Cell fuel increased by 20.25% and
3.37% with B, 0% and 0% with C, 0.10% and 0.02% with D1, and 0.57% and
0.09% with D2. Pages did not change. Six unannotated chains had identical
work and at most 0.002% fuel variation.

### Disconnected annotation after 512 wrappers

| Mode | Outcome | Work | Cell fuel lower bound | Native peak bytes | Cell peak bytes | Pages |
|---|---|---:|---:|---:|---:|---:|
| A | RowLimit | 406,153 | 142,531,929 | 5,936,510 | 3,679,943 | 81 |
| B | Success | 77,971 | 25,956,808 | 1,870,640 | 1,404,969 | 42 |
| C | Success | 484,124 | 158,017,680 | 5,936,510 | 3,679,943 | 81 |
| D1 | Success | 78,101 | 26,001,674 | 1,870,640 | 1,404,969 | 42 |
| D2 | Success | 107,489 | 35,335,322 | 1,870,640 | 1,404,969 | 42 |

Compare fuel within this 432,992-byte instrumented component. The
[checkpoint probe](source-analysis.md#measurements-and-recommendation-2d4a)
has different code. The CSV records source bytes, physical rows, requested
byte peaks, pages and cumulative work. `selection` indicates a request for
the selective policy. `preflight` counts D1's scan. `first_*` records the
first attempt. The memory columns ending in `_parse` and `_between` count
live requested bytes after parsing and between attempts. Zero in a retry-only
field means no restart. Cell peaks include the input and overlapping buffers.

### Limits of the triggers

D1 read the parser's annotation bit and charged one unit for the root-count
gate. With at least 128 definitions it charged one unit per root inspected.
It counted unannotated unary definitions with a direct one-argument name
application as the body. The scan stopped at 128 candidates. No name
resolution or dependency index was needed. At 127 and 128 disconnected
wrappers D1 spent 122,572 and 18,319 units respectively. Parenthesizing
every call hid a 512-chain. Calling the predecessor twice per definition
exhausted rows at depth 14. Conversely, 128 shallow calls after 369
annotated pairs pushed D1 past the budget while A and B completed.
Counts cannot reliably distinguish width from dependency depth.

D2 charged one unit after draining each annotated file's top-level
definition and sampled the live row count. If another definition remained,
crossing the threshold signaled a restart. A single definition can exceed
the limit before a sample. At 63, 64 and 65 disconnected wrappers D2 cost
32,624, 37,003 and 37,142 units. Restarting at 64 exceeded A's 33,522.
With 256 annotated pairs followed by 256 wrappers, D2 finished at 2,064,430
units while C exhausted work. With 259 pairs D2 also exhausted work.
At 512 wrappers an alias, shared capture or higher-order escape still
exhausted rows under every policy. C and D2 used up to 2.00× and 1.95×
A's fuel respectively on blocked chains.

An in-place switch cannot undo [frozen replay](../../glia/frontend/src/types/schemes.rs).
After k ≥ 1 conservative unary wrappers, wrapper i has 2i binary rows for
i ≤ k. Later argument joins can fold, but the replayed predecessor still
has a fresh binary latent handle. The other join adds one row per level.
The total for N wrappers becomes N(N + 1)/2 + kN − k(k − 1)/2. Even k = 1
needs 131,840 rows at N = 512. Rewriting old handles would require a new
proof for existing facts, frozen plans and diagnostic correspondence.

Both retries reused parsed command syntax, discarded tentative tables and
started a fresh graph. The fixture prelude was parsed again when needed.
One remaining checker allowance and one 2,000,000,000-unit Cell grant
covered both attempts. No semantic, allocation or work error triggered a
retry. The CSV preserves the restart cause and terminal outcome. Requested
live bytes returned to the post-parse level at all 164 restart points.
Wasm pages cannot shrink. C reused existing pages in 54 of 55 retries.
D2 needed no additional pages in 57 of 109 retries and grew by up to 50.
Restart-specific allocation and fuel fault injection remain outstanding.

## R3 qualification decision

Use the [core library](https://github.com/wetware/ww/issues/1101) and
[pinned snapshot](https://github.com/wetware/ww/issues/1121) workloads to
measure real annotation density, module boundaries, aliases, callbacks,
lookup distance and retained rows. Separate cold source checking from
lowering and execution. If replay growth dominates, reconsider an early
restart with the full closure proof and a cumulative budget.

If fallback dominates or exceeds practical budgets, revisit the
[2c.6 seeded capture-discovery investigation](planning-measurements.md#seeded-capture-discovery-deferred)
first. It tested mutation-derived capture seeds on graph workloads.
It did not qualify this library workload. Any follow-up must establish
complete capture discovery across repeated merges, older variables,
nested marks and captured union operands against the full-scan oracle.
Keep production qualification open.

# Guarded planning measurements (2c.6.1)

**Independent unary definitions now cost 24n + 36 work units with the
default planner.** At 1,024 definitions the full scan costs 5,277,739 units
and guarded planning costs 24,612. A constant fraction of full scans
still gives quadratic growth. See the [proof](schemes.md#guarded-planning)
and the [deferred alternative](#seeded-capture-discovery-deferred).

## Replay

The integration base is [`1534dd01`](https://github.com/wetware/ww/commit/1534dd012b85b35324986ce22e114c03dcbc0313).
With the [P3 prerequisites](parser.md#replay), run from the repository root.

```sh
python3 tests/glia/measure.py > planning.csv
```

[The script](../../tests/glia/measure.py) runs the serial native probe and
the ordinary Cell suite once each. It pairs outcomes, graph counters and
work for all 98 samples. Ten cases run the [previous seven modes](endpoint-measurements.md#replay-and-scope)
and J. Nine additional cases run I and J. The historical modes
A, B, C, D, E, H and I explicitly select `Planning::Full`. I and J both
use checked joins and `Graph::default()`. J calls `Graph::begin` directly
to exercise the guarded default. Each Cell fuel figure is a lower bound
for one request, including reporting. The scheduler still grants up to
2,000,000,000 units. The graph quotas and fixture budgets are unchanged.

All pairs matched. All 19 I/J comparisons preserved outcomes, physical
rows and equalities, logical counts, replay work and reduction counters.
The [five expansion graphs](../../glia/frontend/tests/fixtures/families.rs)
are residual (867 bytes), purity (348), neutral (364), input (392)
and pins (492). Both planners completed all five. Residual installed
16 summaries, purity installed six prefixes and pins installed 15 endpoints
through main, with 66 rows and 47 equalities. Both private depths retained
one equality. Logical counts come from native fixture arithmetic.

## Planning and fallback

Unary includes main. The nine additional controls omit main. Mixed
refines an older variable to an arrow over a union every eighth declaration.
Capture does so every time. Both alternate merge direction. Late uses
an older empty row. Fixed allocates a fresh empty row each time. Pinned
adds a purity obligation. Nested encloses each capture in a second mark
so the inner declaration declines and the outer succeeds.

Local / full counts J decisions. Guard work includes the declined subset
shown after the slash. Full discovery after decline includes table setup
and both capture and local traversal. It excludes the guard, classification
and replay. These are parts of cumulative work. On every all-decline
workload the exact extra charge equals guard work.

| Case | Local / full | Guard / declined | Full discovery after decline | Total work I → J | Cell fuel I → J |
| --- | ---: | ---: | ---: | ---: | ---: |
| residual | 0 / 16 | 16 / 16 | 5,865 | 16,563 → 16,579 | 3,063,864 → 3,065,963 |
| purity | 0 / 7 | 7 / 7 | 16,169 | 63,122 → 63,129 | 14,979,520 → 14,980,554 |
| neutral | 15 / 1 | 45 / 2 | 451 | 4,204 → 1,302 | 1,381,048 → 566,992 |
| input | 5 / 0 | 9 / 0 | 0 | 4,249 → 3,157 | 1,061,611 → 708,777 |
| pins | 1 / 17 | 18 / 17 | 5,454 | 8,361 → 8,372 | 2,184,174 → 2,183,202 |
| private12 | 12 / 1 | 13 / 1 | 21 | 1,443 → 334 | 629,226 → 265,967 |
| private24 | 24 / 1 | 25 / 1 | 21 | 5,001 → 622 | 1,826,004 → 389,786 |
| unary256 | 257 / 0 | 513 / 0 | 0 | 336,427 → 6,180 | 93,045,718 → 2,415,211 |
| unary512 | 513 / 0 | 1,025 / 0 | 0 | 1,328,171 → 12,324 | 365,320,441 → 4,672,183 |
| unary1024 | 1,025 / 0 | 2,049 / 0 | 0 | 5,277,739 → 24,612 | 1,448,021,384 → 9,180,711 |
| mixed256 | 224 / 32 | 544 / 96 | 46,080 | 379,986 → 52,258 | 103,388,094 → 14,846,227 |
| mixed512 | 448 / 64 | 1,088 / 192 | 185,344 | 1,505,442 → 197,698 | 407,586,619 → 54,663,350 |
| mixed1024 | 896 / 128 | 2,176 / 384 | 743,424 | 5,992,770 → 768,130 | 1,618,771,405 → 209,641,012 |
| capture256 | 0 / 256 | 768 / 768 | 692,992 | 698,626 → 699,394 | 179,911,209 → 179,965,043 |
| capture512 | 0 / 512 | 1,536 / 1,536 | 2,762,240 | 2,773,506 → 2,775,042 | 711,547,352 → 711,654,857 |
| late256 | 0 / 256 | 768 / 768 | 625,664 | 630,786 → 631,554 | 177,299,528 → 177,353,362 |
| fixed512 | 512 / 0 | 1,024 / 0 | 0 | 1,454,850 → 14,338 | 368,462,063 → 5,334,897 |
| pinned256 | 0 / 256 | 256 / 256 | 397,824 | 414,978 → 415,234 | 95,577,100 → 95,606,742 |
| nested256 | 256 / 256 | 1,536 / 768 | 692,992 | 1,390,978 → 705,538 | 357,254,726 → 181,756,248 |

At mixed 1,024 the 128 declines cost 384 guard steps. The subsequent
full discoveries cost 743,424 units, about 97% of total work. The nested
control also retains a quadratic term. In both cases each doubling of
the earlier graph makes a late full scan more expensive.

## Visits and scratch

Columns compare I → J. `planning` counts visits, including older handles,
stack entries, equalities and row scans. `older_work` isolates the charged
older type loop. Each initialized visit slot costs one byte and one work
unit. The broader `scratch` counter includes other tables such as replay
substitutions. Older work and table initialization both contribute to
fallback work.

| Case | Visits | Older walk work | Type slots | Row slots |
| --- | ---: | ---: | ---: | ---: |
| unary256 | 199,434 → 1,029 | 264,196 → 0 | 66,820 → 514 | 258 → 1 |
| unary512 | 792,074 → 2,053 | 1,052,676 → 0 | 264,708 → 1,026 | 514 → 1 |
| unary1024 | 3,157,002 → 4,101 | 4,202,500 → 0 | 1,053,700 → 2,050 | 1,026 → 1 |
| mixed256 | 222,784 → 28,128 | 291,120 → 35,424 | 74,496 → 9,536 | 8,704 → 1,088 |
| mixed512 | 887,936 → 111,552 | 1,163,872 → 143,552 | 296,448 → 37,504 | 33,792 → 4,224 |
| mixed1024 | 3,545,344 → 444,288 | 4,654,272 → 577,920 | 1,182,720 → 148,736 | 133,120 → 16,640 |
| capture256 | 395,264 → 395,264 | 491,264 → 491,264 | 131,840 → 131,840 | 66,048 → 66,048 |
| capture512 | 1,576,960 → 1,576,960 | 1,965,568 → 1,965,568 | 525,824 → 525,824 | 263,168 → 263,168 |
| late256 | 394,240 → 394,240 | 491,264 → 491,264 | 131,840 → 131,840 | 256 → 256 |
| fixed512 | 788,992 → 2,560 | 1,047,552 → 0 | 263,168 → 1,024 | 131,840 → 512 |
| pinned256 | 198,656 → 198,656 | 261,632 → 261,632 | 66,048 → 66,048 | 66,048 → 66,048 |
| nested256 | 789,504 → 396,800 | 981,376 → 491,264 | 263,680 → 132,864 | 132,096 → 66,560 |

In the unary fixture the full scan visits 2, 4, …, 2n+2 older handles
across successive declarations including main. Their resolved walks
cost 4(n+1)². Table initialization costs n² + 6n + 6. The remaining
20n + 33 covers construction, finite checks, local traversal, replay
and commit. Guarded planning replaces both quadratic terms with 2n + 1
guard steps and 2n + 3 visit slots. These formulas describe this fixture
only. The harness asserts the trend without fixing absolute budgets.

## Memory and build effects

Peak and retained requested bytes matched between I and J for every
case. The short-lived tables did not determine the peak. Page counts
can move either way. They include allocator and linear memory effects.

| Case | Native peak / retained | Cell peak / retained | Cell pages I → J |
| --- | ---: | ---: | ---: |
| unary256 | 285,430 / 223,878 | 244,238 / 188,822 | 21 → 22 |
| unary512 | 570,102 / 447,110 | 479,758 / 377,238 | 26 → 25 |
| unary1024 | 1,139,446 / 893,574 | 950,799 / 754,070 | 34 → 34 |
| mixed256 | 184,432 / 146,432 | 173,944 / 126,464 | 20 → 20 |
| mixed512 | 368,752 / 292,864 | 339,576 / 252,928 | 24 → 24 |
| mixed1024 | 737,392 / 585,728 | 670,841 / 505,856 | 31 → 31 |
| capture256 | 328,816 / 246,784 | 299,130 / 208,896 | 22 → 22 |
| capture512 | 657,520 / 493,568 | 589,946 / 417,792 | 27 → 27 |
| late256 | 279,856 / 197,824 | 270,567 / 180,336 | 22 → 22 |
| fixed512 | 411,760 / 329,728 | 364,664 / 274,432 | 24 → 24 |
| pinned256 | 242,832 / 201,760 | 210,073 / 160,800 | 21 → 21 |
| nested256 | 391,280 / 309,248 | 347,257 / 257,024 | 23 → 23 |

On wasm32 the declaration mark grew from 28 to 32 bytes. The transaction
grew from 284 to 320 bytes including eight new counters. Binding and use
records stayed at 136 and 52 bytes. No persistent index is required.

### Default compared with opt-in

The tables above use the default build. Against
[`9b9e45a1`](https://github.com/wetware/ww/commit/9b9e45a1a9b5cc475d2791ac6d3c662c9252898b),
all 98 pairs preserved outcomes, failure locations, logical and physical
counts, planning and replay counters, charged work, native and Cell peak
and retained requests, and Cell pages. Each Cell fuel lower bound changed
by −1 unit in A through E, −2 in H, +2 in I and +8 in J. The probe grew
by 52 bytes to 317,896 bytes. Its SHA-256 is
`59a5b05d2f23d50da0289846a4b776906ace9b2f14756ec478ea55e909f37086`.

### Earlier cross-build observations

The [opt-in build](https://github.com/wetware/ww/commit/9b9e45a1a9b5cc475d2791ac6d3c662c9252898b)
gave the following results against the [previous build](endpoint-measurements.md#default-compared-with-opt-in).
All 70 existing cases retained outcomes, failure positions, counters,
work, retained bytes and pages. Discovery released type scratch before
classification. On pins, mode B requested 88 fewer peak bytes on each
target. Cell peaks also fell by 21 bytes in D, E and H. Other peaks held.
Fuel lower bounds rose by 0.21% (input A) to 5.18% (private24 D).
This comparison includes changed code generation, instrumentation and
reporting. The probe grew by 4,120 bytes to 317,844 bytes, SHA-256
`dcf60871eafd4d07429137737862c4bbb040f16f8e801ca183da6f12365e9698`.
The [4.95% increase](prefix-measurements.md#other-controls-in-the-same-component)
on the 492-byte E graph belongs to the earlier prefix comparison.

## Seeded capture discovery (deferred)

The [2c.6 experimental data](planning-experiments.csv) preserve 90
native/Cell pairs from the same integration base. The separate 321,038-byte
component had SHA-256
`e90d08c3df102ef4dd98be05498ab6bdc44668094d2d8b017452f752045a38c9`.
All five experimental planners used default replay and checked joins.
Compare fuel within that component. The current I and J runs reproduced
the experimental full and guard work, visits, table sizes and requested
bytes on all 18 shared workloads.

- **full** used the existing scan. **dense** skipped eligible walks
  but still initialized whole-graph tables. Unary 1,024 still cost
  1,077,287 units.
- **guard** used local tables. **strict** additionally declined any new
  row. That missed main on unary and every declaration on fixed512.
  Fixed512 cost 1,455,362 units with strict and 14,338 with guard.
- **seed** inspected the suffix even with equalities. Each older loser
  or older variable winner supplied a seed. Resolve the seed after all
  merges and inspect its final shape even if the representative remains
  old. Follow local children and close captured union operands before
  local discovery. Unchanged older subtrees can stop if every mutation
  beneath them supplies its own seed.

In the CSV, `oldn` counts earlier handles scanned and `oldwork` their walk
cost. `typeinit` and `rowinit` count visit slots. `late` counts trail
declines and `miss` is the declined subset of `guard`. For seed, `capture`
includes suffix inspection, seed walks and captured operand closure.
`replay` is charged work. Memory figures are requested bytes.

| Experiment | Guard work / fuel | Seeds / capture work | Seed total work / fuel |
|---|---:|---:|---:|
| unary1024 | 24,612 / 9,333,026 | 0 / 2,050 | 24,613 / 9,355,470 |
| mixed1024 | 768,130 / 201,894,020 | 128 / 3,264 | 27,842 / 10,495,655 |
| capture512 | 2,775,042 / 682,875,148 | 512 / 5,888 | 25,346 / 8,883,605 |

The experimental advantage on captured workloads warrants further study.
General discovery would need a completeness proof across repeated merges,
old winners acquiring shapes, overlapping marks and every classifier that
consumes capture information. The guard keeps all equality-bearing plans
on the existing full path.

## Validation

The [validation commands](prefix-measurements.md#correctness-and-recovery)
passed formatting, targeted Clippy, 35 structural fixtures, 135 native
tests, one compile-fail doctest and the pinned WASI P3 builds. The ordinary
suite ran 152 Cell cases including the 98 paired samples.

- The same-graph comparison checked 320 inner and outer plans across five
  replay policies. Public checks covered both merge orientations, shared
  weak types, aliases, nested occurrences, ordered slots, unused obligations
  and a prior pin under a subsequent typed constraint.
- The [direct constructor test](../../glia/frontend/tests/factoring_metrics.rs)
  observed 257 local plans on unary256 including main. Both merge
  orientations in the capture control required a full scan.
- The scheme, projection, prefix and endpoint oracles explicitly use full
  planning when freezing declarations. This isolates replay differences.
  The projection oracle checked 5,565 shapes. Each of the five policies
  accepted 49,276 assignments.
- The [fault sweeps](../../glia/frontend/tests/conflict_allocation.rs)
  measure each successful budget before injecting failures. Factoring,
  projection, prefix and endpoint trials use the default. Together with
  the explicit planner trials they exercised 264 allocation failures and
  2,771 work cutoffs. All rolled back and retried with the exact budget.
  The planner subset covered 63 allocation failures and 407 cutoffs across
  local discovery and late fallback. It also checked poisoning and stale IDs.
  Optional evidence failures preserved the typed conflict and pin instance.
  Two declines in the late trial added six work units over full planning.

## Limits

The guard removes both quadratic terms on independent declarations.
The extra charge on declines can move a work cutoff. These graph
controls do not establish the decline rate in source programs. Large
nested intervals, repeated finite checks, exponential prefix growth and
unsupported replay shapes remain risks.

**Revisit seeded capture discovery during 2d if full-scan fallback
dominates representative source workloads or exceeds practical budgets.**
Measure lexical shadowing, weak bindings, nesting, declaration mix, actual
calls and end-to-end fuel with integrated source inference. Production
qualification remains open. Structural validation does not execute Glia
source or qualify rendered diagnostics.

# Repeated explicit purity constraints (2c.5b.1)

**Ordered covering prefixes are enabled by default.** The 348-byte control
completes under its existing budget. In the same build the other nine
controls keep their outcomes, graph sizes, replay work and memory. The
largest increase on those controls is 15 charged units. A change to solver
ordering, a conflicting evidence trace or significant classification cost
on a broader workload would require reassessment.

The [algorithm and proof](schemes.md#ordered-covering-prefixes-2c5b1)
apply to hand-built graph judgments. Production qualification remains
open, including integrated source inference and end-to-end P3 resource
measurements. The [492-byte endpoint follow-up](endpoint-measurements.md)
also enables certified pinned endpoints by default.
Independent-definition planning remains quadratic.

## Replay

The integration base is [`e473c708`](https://github.com/wetware/ww/commit/e473c708914c15dfe554d0a0cb39fda05285fbb9).
With the [P3 prerequisites](parser.md#replay), run from the repository root.

```sh
python3 tests/glia/measure.py > prefix.csv
```

[The script](../../tests/glia/measure.py) runs the serial native probe
and the ordinary Cell suite from one invocation. This campaign paired 60 samples
by fixture and mode and checked every graph counter. The current script adds
ten samples in mode I. The [first five
modes](projection-measurements.md#replay) remain independent. A and C
use full replay. B and D use factoring. E explicitly calls
`Graph::summarizing()` for bounded projection without covering. H now calls
`Graph::covering()` to preserve the policy measured here. I calls
`Graph::default()` to include certified pinned endpoints.
A and B use raw unions.
C, D, E, H and I use checked joins. No baseline file is an input.

## Default policy comparison

The tables below use the 2c.5b.1 build. Compared with
[`df2c0f28`](https://github.com/wetware/ww/commit/df2c0f2878eef5c3902d16c25e4bca6a85e074d0),
all 60 pairs retained their outcome, failure location, graph counters,
charged work, native and Cell peak and retained bytes, and Cell pages.
Each of the ten E fuel lower bounds increased by 72 units. Each H
lower bound decreased by 72. All 40 A through D values were unchanged.
The component grew by 203 bytes to 296,591 bytes. Its SHA-256 is
`9e990ea91342f2b2fb713faef3dfa8e7d88167073d1dbdcbcf395335993ea61c`.

The [direct constructor regressions](../../glia/frontend/tests/factoring_metrics.rs)
bypass the mode selector. The default installs six prefixes on the
348-byte graph and 16 summaries on the 867-byte graph. The projection
and prefix fault tests and ordinary Cell probes select their respective
policies explicitly. Changing the default leaves those controls independent.

## The 348-byte graph

Before 2c.5b.1, default replay exhausted rows during the second
call at level 6. The same failure occurs in A through E in the new
build. All modes use 2,097,152 work units, 65,536 rows and 131,072
equalities as limits. The sample includes all declarations. H finishes
the final declaration. The separate `prefix` control also instantiates it.

| Metric | E · failed call 6.2 | H · level 6 complete |
|---|---:|---:|
| Direct successful uses | 26 | 30 |
| Logical calls | 8,781 | 24,405 |
| Logical joins | 28,124 | 78,124 |
| Logical equalities | 24,593 | 68,341 |
| Logical explicit pins | 7,031 | 19,531 |
| Physical rows | 65,536 | 2,771 |
| Physical unknowns | 26,703 | 1,505 |
| Physical binary unions | 38,831 | 1,264 |
| Physical equalities | 24,593 | 1,516 |
| Replay work | 224,419 | 20,160 |
| Factoring work | 119,114 | 12,608 |
| Projection attempts declined / work | 6 / 49 | 7 / 50 |
| Prefix attempts / installed / declined | 0 / 0 / 0 | 7 / 6 / 1 |
| Prefix work / declined work | 0 / 0 | 13,924 / 1 |
| Prefix omission bytes | 0 | 10,224 |
| Total charged work | 470,257 | 63,121 |
| Native peak / retained bytes | 5,899,900 / 4,734,720 | 422,384 / 339,968 |
| Cell peak / retained bytes | 3,746,290 / 3,029,616 | 281,958 / 232,304 |
| Cell pages | 78 | 22 |
| Cell fuel lower bound | 139,401,581 | 14,795,976 |

[Native arithmetic](../../glia/frontend/tests/factoring_metrics.rs)
counts complete calls from fixture fan-out. Physical counts include
partial allocations before rollback. Peak and retained values count
requested bytes, including reusable capacity. Fuel is the host's lower
bound for the whole Cell request. The failed and successful samples
cover different amounts of the source graph.

The leaf plan starts with six replayable rows and one pin. For a plan
with R rows and Q equations, each new declaration checks five children
and adds three actuals and ten links. Its replay retains 3 + 2R rows
and 2(Q + 2) equations. The logical tree still branches five ways.
Growth of the physical plan remains exponential in depth.

Across all freezes the classifier allocates 2,763 temporary facts
cumulatively. It writes 2,556 omission indices, including the final
plan. These live indices exclude spare capacity. The original plans,
ordered joins and nested uses already store the evidence. Across calls
the replay loop skips 3,960 rows and 2,175 equalities. These are counts
of immediate physical skips, not the logical expansion. Replay work
includes dense substitutions, skips and failed replay. Planning, solver
and direct construction also contribute to total work.

## Other controls in the same component

The 867-byte control has the same work budget as the 348-byte graph.
All other controls use 8,000,000 units. The table gives H measurements
and the E fuel comparison. Each declined attempt here cost one unit.
There were no installed prefixes on these controls.

| Control | Rows | Equalities | H work | Declines | Pages | E fuel lower bound | H fuel lower bound |
|---|---:|---:|---:|---:|---:|---:|---:|
| 867 bytes | 187 | 122 | 16,563 | 0 | 18 | 2,969,220 | 2,969,151 |
| 364 bytes | 2 | 0 | 4,204 | 0 | 17 | 1,325,051 | 1,324,982 |
| 392 bytes | 3 | 0 | 4,249 | 0 | 18 | 1,032,707 | 1,032,638 |
| 492 bytes · RowLimit at 16.1 | 65,536 | 65,519 | 1,020,124 | 15 | 122 | 315,729,849 | 315,731,964 |
| Private 12 | 3 | 1 | 1,442 | 1 | 17 | 593,471 | 593,533 |
| Private 24 | 3 | 1 | 5,000 | 1 | 17 | 1,730,725 | 1,730,787 |
| Independent 256 | 2 | 0 | 336,427 | 0 | 21 | 89,319,132 | 89,319,063 |
| Independent 512 | 2 | 0 | 1,328,171 | 0 | 26 | 350,636,489 | 350,636,420 |
| Independent 1,024 | 2 | 0 | 5,277,739 | 0 | 34 | 1,389,883,148 | 1,389,883,079 |

These controls exercise cheap declines. A late mismatch can still pay
for the whole eligibility scan and scratch before retaining full replay.
The malformed final link in the allocation test costs 518 total work
units including replay and commit, versus 501 on the eligible version.

In the original opt-in build (`df2c0f28`), the 50 existing pairs
matched the [integration campaign](projection-measurements.md) except
for component size, digest and fuel. The 492-byte E case rose from
300,850,840 to 315,729,777 fuel units (+4.95%). E and H differed by
2,259 units in that build. The cross-build change includes code generation, new
tests and counter reporting. The campaign cannot isolate their shares.

On wasm32, `SchemeStats` grew from 68 to 96 bytes. `Binding` remains
140 bytes, `Use` 52 bytes and an effect row 28 bytes. The original
opt-in probe grew from 281,808 to 296,388 bytes. Its SHA-256 was
`a7ec5ba5f024a6d2ce58ce4361590ed52132f5415236fc36ba27227dcf6beedf`.

## Correctness and recovery

- [The prefix oracle](../../glia/frontend/tests/prefix_oracle.rs) compares
  1,152 joint decisions with full replay. It repeats 1,080 conflicts
  with only mandatory evidence. Another 324 ordered layouts compare
  three late writes each. Tests distinguish identical spans by instance,
  compare competing pins, check aliases and late captures and retain the
  counterexample where another cover changes the selected replay.
- [The shared probe](../../glia/frontend/tests/fixtures/families.rs)
  follows omitted paths across all six levels, checks child ranges,
  pin ordinals and ordered join operands, then rejects A, B and their
  union with a new typed label. An empty retry succeeds.
- [The scheme oracle](../../glia/frontend/tests/scheme_oracle.rs) compares
  all six modes across 1,807 classes and four encodings.
  [The finite projection oracle](../../glia/frontend/tests/summary_oracle.rs)
  checks four replay policies against 89,040 assignments each. Each
  accepts 49,276 and rejects 39,764.
- [The fault tests](../../glia/frontend/tests/conflict_allocation.rs)
  inject each allocation failure and every insufficient work budget
  for both a successful prefix and a malformed suffix. All 80 allocation
  failures and 1,019 work failures rolled back and allowed exact
  same-graph retries. Tests reject stale IDs and preserve mandatory
  evidence when optional allocation or work fails.

Local validation passed 117 native tests, one compile-fail doctest,
35 structural source fixtures and 113 ordinary Cell cases. The structural
validator checks the manifest and sources without executing Glia programs.
Additional validation used the following commands.

```sh
cargo fmt --all -- --check
python3 tests/glia/conformance/validate.py
cargo clippy --locked -p glia-frontend -p glia-parser-probe --all-targets -- -D warnings
cargo clippy --locked -p ww --test glia_parser -- -D warnings
cargo test --locked -p glia-frontend -- --include-ignored --nocapture
cargo +nightly-2026-08-30 build --locked -p glia-frontend --lib --target wasm32-wasip3 -Zbuild-std=std,panic_abort
```

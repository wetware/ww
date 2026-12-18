# Explicit pin replay (2c.5b.2)

**All five expansion regressions complete by default** in native and
ordinary P3 Cells. `Graph::default()` and `Graph::endpoints()` complete
the [492-byte control](../../glia/frontend/tests/fixtures/pinned492.glia)
through `main`. `Graph::covering()` exhausts rows on the first call at
level 16. The [proof](schemes.md#pinned-endpoints) covers closed private
descendants and retains the exposed binary and its explicit pin for
every use. The other nine controls each cost at most one extra work unit.

Production qualification remains open. These are hand-built graph
judgments. The structural checks do not execute Glia programs. Integrated
source inference, diagnostic rendering and end-to-end resource qualification
in ordinary Cells still require separate evidence. The 348-byte graph still
has exponential physical growth. Independent-definition planning remains
quadratic. Unsupported endpoint shapes can still exhaust resources.

## Replay and scope

The integration base is [`eef265ba`](https://github.com/wetware/ww/commit/eef265ba7ea45545fbce3277aaad67492ae5d992).
With the [P3 prerequisites](parser.md#replay), run from the repository root.

```sh
python3 tests/glia/measure.py > endpoints.csv
```

[The script](../../tests/glia/measure.py) runs the serial native measurements
and ordinary Cell suite in one invocation. It pairs ten fixtures across
seven modes and checks the physical counters, charged work and outcomes.
All 70 pairs matched. The native harness separately counts logical
occurrences from fixture fan-out through complete calls. Mode A uses raw
unions and full replay. B uses raw unions and factoring. C and D repeat
those policies with checked joins. E selects `Graph::summarizing()`,
H selects `Graph::covering()` and I exercises `Graph::default()`.
All three use checked joins. The differential oracles and fault tests
select the individual policies explicitly.

The [direct constructor regressions](../../glia/frontend/tests/factoring_metrics.rs)
bypass the mode selector. The default installs 16 summaries on the
867-byte graph, six prefixes on the 348-byte graph and 15 endpoint
reductions on the 492-byte graph.

## Default compared with opt-in

The tables below use the default build. Against
[`1ce05e9e`](https://github.com/wetware/ww/commit/1ce05e9e87a6c4bf6e06382e849ba2e64e5e3fce),
all 70 pairs retained their outcomes, failure locations, logical and
physical counts, optimization counters, charged work, native and Cell
peak and retained bytes, and Cell pages. Each H fuel lower bound rose
by 72 units. Each I lower bound fell by 72 units. All 50 A through E
values were unchanged. The component grew by three bytes to 313,724
bytes. Its SHA-256 is
`255e59b472740a90a88ed7f11b80cbad7dd1acce608b4003cecf6140ae7858c3`.

## The 492-byte graph

The limits remain 65,536 rows, 131,072 equalities and 8,000,000 work
units. The failed sample includes partial physical allocations before
rollback. The successful sample includes more calls and commits.

| Metric | H · failed call 16.1 | I · through main |
|---|---:|---:|
| Successful direct uses | 30 | 33 |
| Direct joins | 30 | 34 |
| Logical calls | 131,038 | 393,179 |
| Logical joins | 131,038 | 393,180 |
| Logical equalities, all explicit pins | 65,519 | 196,589 |
| Physical rows | 65,536 | 66 |
| Physical binary unions | 65,520 | 48 |
| Physical unknowns | 0 | 0 |
| Physical equalities, all explicit pins | 65,519 | 47 |
| Replay work | 295,054 | 643 |
| Factoring work | 327,655 | 306 |
| Projection declines / work | 15 / 209 | 17 / 777 |
| Prefix declines / work | 15 / 15 | 17 / 17 |
| Endpoint attempts / installed / declined | 0 / 0 / 0 | 17 / 15 / 2 |
| Endpoint check and installation work / declined work | 0 / 0 | 302 / 2 |
| Live endpoint omission bytes | 0 | 240 |
| Replay work inside endpoint plans | 0 | 609 |
| Total charged work | 1,020,124 | 8,361 |
| Native peak / retained bytes | 7,563,320 / 6,316,416 | 48,142 / 36,038 |
| Cell peak / retained bytes | 5,079,249 / 4,217,344 | 46,362 / 28,790 |
| Cell pages | 122 | 18 |
| Cell fuel lower bound | 315,869,000 | 2,117,351 |

The first pinned declaration has no pinned children to omit. The final
`main` has no direct outer pin. Each decline costs one unit. Each of the
other 15 plans stores four 32-bit omission indices. The 240 bytes exclude
spare capacity. Existing declaration rows and nested uses supply the
remaining proof. No additional scratch table is allocated. The 29 uses of
those plans skip 58 rows and 58 equalities directly. The unexpanded logical
tree contains more pins than the physical equality limit.

The isolated model estimated 66 rows, 47 equalities and 8,044 units.
The physical counts match. The additional 317 units comprise 17 prefix
checks, 242 endpoint checks and 58 operand lookups. The model already
charged 60 omission writes. Those writes are part of the 302 measured
units. The 609 units inside endpoint plans are part of total replay work.
The model used a separate component and selected the shape by construction.

## Other controls

All nine retain their H outcomes, physical and logical counts, replay
work, peak and retained bytes and pages in I. Each declined attempt in
this table costs one work unit. Both fuel columns give lower bounds for
the entire Cell request.

| Control | Rows | Equalities | I work | Declines | Pages | H fuel | I fuel |
|---|---:|---:|---:|---:|---:|---:|---:|
| 867 bytes | 187 | 122 | 16,563 | 0 | 18 | 2,980,488 | 2,980,415 |
| 348 bytes | 2,771 | 1,516 | 63,122 | 1 | 22 | 14,809,183 | 14,809,250 |
| 364 bytes | 2 | 0 | 4,204 | 0 | 18 | 1,330,841 | 1,330,768 |
| 392 bytes | 3 | 0 | 4,249 | 0 | 18 | 1,033,187 | 1,033,114 |
| Private 12 | 3 | 1 | 1,443 | 1 | 17 | 599,244 | 599,311 |
| Private 24 | 3 | 1 | 5,001 | 1 | 18 | 1,736,056 | 1,736,123 |
| Independent 256 | 2 | 0 | 336,427 | 0 | 21 | 89,342,824 | 89,342,751 |
| Independent 512 | 2 | 0 | 1,328,171 | 0 | 26 | 350,677,589 | 350,677,516 |
| Independent 1,024 | 2 | 0 | 5,277,739 | 0 | 34 | 1,389,959,064 | 1,389,958,991 |

A late mismatch can still pay for the entire type scan. Exposing a child
in a second arrow in the allocation test costs 16 eligibility units
and 331 total units. The corresponding successful plan costs 19 units
including writes and 307 total units.

## Original opt-in build compared with integration

The [previous 60 samples](prefix-measurements.md) came from the same
source tree as the integration merge. Every existing mode retained its
outcomes, failure positions, graph counters and work. Requested peak
and retained bytes fell in every sample, including reusable capacity.
Native peaks fell by 32–24,576 bytes and Cell peaks by 16–12,288 bytes.
Retained bytes fell by 32–16,384 and 16–8,192 respectively. On wasm32
the plan remains 72 bytes and each use remains 52 bytes. The new
reduction tag allows a 136-byte binding, down from 140. Transaction-local
`SchemeStats` grew from 96 to 124 bytes.

Eight samples used 18 pages instead of 17. These were the 364-byte graph
in C, D, E and H and private depth 24 in B, D, E and H. Other page counts
were unchanged. Fuel lower bounds changed by −56,759 to +136,964 units.
The largest relative increase was 0.95% on private depth 12 in E.
The earlier [4.95% cross-build observation](prefix-measurements.md#other-controls-in-the-same-component)
on the 492-byte E graph still applies to that earlier comparison.

The probe grew by 17,130 bytes to 313,721 bytes. Its SHA-256 is
`8d8b6dd53b93f868b805e5ac94175f82880373c23717aff75ff95498c9fc2809`.
The build includes the extra probe, reporting and implementation.
Cross-build measurements cannot isolate their individual costs.

## Validation

- The [endpoint oracle](../../glia/frontend/tests/endpoint_oracle.rs)
  compared 512 joint assignments with full replay. It repeated 480
  conflicts with only mandatory evidence. It checked both transaction
  orders at depth 13 and compared all 255 ordered pin paths at depth 8.
  The three-definition negative control lost the selected pin and instance
  when it folded the endpoint. Full replay cannot reach depth 16.
- The [shared probe](../../glia/frontend/tests/fixtures/families.rs)
  checked both operand roles across 15 reductions in native and ordinary
  Cells. A late typed operation selected the prior alias pin. A subsequent
  empty retry succeeded.
- The [scheme oracle](../../glia/frontend/tests/scheme_oracle.rs)
  compared seven modes over 1,807 classes and four encodings.
  The [projection oracle](../../glia/frontend/tests/summary_oracle.rs)
  checked 89,040 assignments per policy. All five accepted 49,276 each.
- The [fault tests](../../glia/frontend/tests/conflict_allocation.rs)
  injected 67 allocation failures and 638 work cutoffs across success
  and late fallback. All rolled back and retried with the exact budget.
  Tests also checked stale IDs and mandatory evidence under optional
  proof allocation and work failures.

The [validation commands](prefix-measurements.md#correctness-and-recovery)
passed formatting, targeted Clippy, 127 native tests, one compile-fail
doctest, 35 structural fixtures and the pinned WASI P3 build. The
measurement command built the P3 probe and ran 124 ordinary Cell cases.

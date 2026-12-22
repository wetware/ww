# Effect union identities, checkpoint 2c.4

The 364-byte neutral chain and 392-byte input chain commit with identities.
The 492-byte explicit-pin chain reaches one more wrapper, then exhausts
rows. The 867-byte and 348-byte controls still exhaust rows at the same
levels. These results cover checker-supplied judgments. Production
resource qualification remains open.

## Method and replay

The [native matrix](../../glia/frontend/tests/factoring_metrics.rs)
parses each Lincoln source separately. Both native tests and ordinary
Wetware Cells construct [the same graphs](../../glia/frontend/tests/fixtures/families.rs).
Neither harness infers the judgments or executes the source program.
Use the [Cell prerequisites](parser.md#replay) and run from the repository root.

```sh
cargo test --locked -p glia-frontend --test factoring_metrics -- --nocapture --test-threads=1
make test-glia-parser
wc -c target/glia/parser.wasm
shasum -a 256 target/glia/parser.wasm
```

| Mode | Scheme replay | Direct construction |
|---|---|---|
| A | Full | `union` |
| B | Factoring | `union` |
| C | Full | `join` and `join_constraint` |
| D | Factoring | `join` and `join_constraint` |

A and B reproduced the [2c.3 baseline](factoring-measurements.md) at
`de682e73` before the change. The tables below compare all modes in the
same new build. Grouped letters mean identical values across that row.
The 867-byte and 348-byte fixtures use 2,097,152 work units each. Other cases
use 8,000,000. Each starts on a new graph. The 867-byte and 348-byte
fixtures use staged callback graphs. The unary controls include the
call from `main` to `tok1`. The input chain's `main` ignores the chain.

### Joins and failure points

Direct counts successful calls to build a union at a declaration site.
Logical adds the unions inherited through each completed use. The
test counts these independently from fixture fan-out. For example,
the input leaf has two unions. Each wrapper adds 32 direct unions and
32 copies of its predecessor's logical count. Logical counts sum across
all declarations including completed calls in a failed declaration.
Physical counts include partially replayed rows in the failed call.
They can therefore exceed the logical counts.

The three elimination counts cover direct construction only. Check
fixed empty on the left first, then fixed empty on the right, then
identical handles. An eliminated join adds no physical union row at a later
use. We do not count such a use as another invocation of the rule.
The final joins feeding explicit equations and pins use
`join_constraint` in C and D.

| Control | Mode | Outcome | Level | Uses | Direct | Logical | Physical unions | Left / right / identical |
|---|---|---:|---:|---:|---:|---:|---:|---:|
| 867 | ABCD | RowLimit | 13 | 24 | 2 | 16,382 | 18,726 | 0 / 0 / 0 |
| 348 | ABCD | RowLimit | 6 | 26 | 4 | 28,124 | 38,831 | 0 / 0 / 0 |
| 364 | AB | RowLimit | 15 | 28 | 28 | 65,504 | 65,535 | 0 / 0 / 0 |
| 364 | CD | Commit | 15 | 29 | 30 | 98,272 | 0 | 29 / 1 / 0 |
| 392 | AB | RowLimit | 3 | 84 | 66 | 65,282 | 65,534 | 0 / 0 / 0 |
| 392 | CD | Commit | 4 | 96 | 99 | 102,563 | 0 | 1 / 5 / 93 |
| 492 | AB | RowLimit | 15 | 28 | 28 | 65,504 | 65,521 | 0 / 0 / 0 |
| 492 | CD | RowLimit | 16 | 30 | 30 | 131,038 | 65,520 | 1 / 14 / 0 |
| Unary 256 | AB | Commit | 256 | 1 | 258 | 259 | 259 | 0 / 0 / 0 |
| Unary 256 | CD | Commit | 256 | 1 | 258 | 259 | 0 | 257 / 1 / 0 |
| Unary 512 | AB | Commit | 512 | 1 | 514 | 515 | 515 | 0 / 0 / 0 |
| Unary 512 | CD | Commit | 512 | 1 | 514 | 515 | 0 | 513 / 1 / 0 |
| Unary 1,024 | AB | Commit | 1,024 | 1 | 1,026 | 1,027 | 1,027 | 0 / 0 / 0 |
| Unary 1,024 | CD | Commit | 1,024 | 1 | 1,026 | 1,027 | 0 | 1,025 / 1 / 0 |
| Private 12 | ABCD | Commit | 12 | 24 | 0 | 0 | 0 | 0 / 0 / 0 |
| Private 24 | AC | RowLimit | 15 | 29 | 0 | 0 | 0 | 0 / 0 / 0 |
| Private 24 | BD | Commit | 24 | 48 | 0 | 0 | 0 | 0 / 0 / 0 |

Each limit occurred in `instantiate`. Levels start at zero. Uses count
completed instantiations across the graph. The 867-byte graph stopped
at the first call of level 13 and the 348-byte graph at the second of
level 6. The 364-byte graph stopped in `main` in A and B. The 392-byte
graph stopped in the 21st call at level 3 in A and B. The 492-byte graph
stopped at the first call of level 15 or 16. Private depth 24 stopped
at the second call of level 15 in A and C. Limits give no language verdict.

### Rows and obligations

All counts precede rollback. Physical unknowns include arguments and
hidden witnesses. The 867-byte and 348-byte counts still include 9,363
and 2,429 hidden witnesses respectively, using the [same replay order](factoring-measurements.md#native-results).
Neither fixture admits a component omission. Only the private chains
skip unknowns. Factoring skips both immediate copies of the leaf and the
two corresponding equations. The declaration keeps one witness and pin.
Nested use paths account for the remaining logical copies. At depths
12 and 24 there are 8,191 and 33,554,431 logical pins across declarations.

| Control | Mode | Rows | Equalities | Physical unknowns | Skipped unknowns |
|---|---|---:|---:|---:|---:|
| 867 | ABCD | 65,536 | 49,094 | 46,808 | 0 |
| 348 | ABCD | 65,536 | 24,593 | 26,703 | 0 |
| 364 | AB | 65,536 | 0 | 0 | 0 |
| 364 | CD | 2 | 0 | 0 | 0 |
| 392 | AB | 65,536 | 0 | 0 | 0 |
| 392 | CD | 3 | 0 | 0 | 0 |
| 492 | AB | 65,536 | 32,752 | 0 | 0 |
| 492 | CD | 65,536 | 65,519 | 0 | 0 |
| Unary 256 | AB | 261 | 0 | 0 | 0 |
| Unary 256 | CD | 2 | 0 | 0 | 0 |
| Unary 512 | AB | 517 | 0 | 0 | 0 |
| Unary 512 | CD | 2 | 0 | 0 | 0 |
| Unary 1,024 | AB | 1,029 | 0 | 0 | 0 |
| Unary 1,024 | CD | 2 | 0 | 0 | 0 |
| Private 12 | AC | 8,193 | 8,191 | 8,191 | 0 |
| Private 12 | BD | 3 | 1 | 1 | 2 |
| Private 24 | AC | 65,536 | 49,151 | 65,534 | 0 |
| Private 24 | BD | 3 | 1 | 1 | 2 |

**Why the explicit-pin chain still exhausts rows.** A trial folding even
the final join of each pin reached `EqualityLimit` at 131,072 equalities
and 17 rows in `main` at level 17. On a three-definition control, a later
input requirement then lost the selected pin and its instance. The
fixed empty result seeded absence before the pin could supply the cause.
We excluded that policy. With a distinct endpoint, the three-definition
test checks the original pin and replay site in all four modes. The
neutral and input variants also match on both assignments to the final
latent row. The count of retained pins still grows with nested replay.

### Native work and requested memory

Planning counts visits to older roots, type nodes, rows and equalities.
Classification counts charged work, including scratch initialization.
Scratch counts entries initialized in dense planning, classification
and replay tables. The columns overlap. Work is the cumulative debit.
The native allocator on ARM64 macOS tracks requested bytes during graph
construction, including simultaneous allocations during growth. Retained
bytes measure graph capacity after commit or rollback. The interval
excludes parsing, stack, allocator overhead and fragmentation.

| Control | Mode | Planning | Classification | Scratch | Work | Peak bytes | Retained bytes |
|---|---|---:|---:|---:|---:|---:|---:|
| 867 | A | 165,515 | 0 | 201,030 | 604,234 | 7,534,342 | 6,313,632 |
| 867 | B | 165,515 | 278,366 | 258,342 | 882,600 | 7,534,342 | 6,313,632 |
| 867 | C | 165,515 | 0 | 201,030 | 604,236 | 7,534,726 | 6,314,016 |
| 867 | D | 165,515 | 278,366 | 258,342 | 882,602 | 7,534,726 | 6,314,016 |
| 348 | A | 66,954 | 0 | 101,946 | 351,090 | 5,899,516 | 4,734,336 |
| 348 | B | 66,954 | 119,114 | 128,308 | 470,204 | 5,899,516 | 4,734,336 |
| 348 | C | 66,954 | 0 | 101,946 | 351,094 | 5,899,900 | 4,734,720 |
| 348 | D | 66,954 | 119,114 | 128,308 | 470,208 | 5,899,900 | 4,734,720 |
| 364 | AB | 132,865 | 0 | 229,911 | 560,274 | 5,192,864 | 3,683,840 |
| 364 | CD | 2,125 | 0 | 964 | 4,204 | 22,320 | 17,254 |
| 392 | AB | 6,576 | 0 | 73,640 | 214,857 | 4,806,813 | 3,195,984 |
| 392 | CD | 872 | 0 | 2,610 | 4,249 | 34,885 | 30,923 |
| 492 | A | 165,645 | 0 | 230,043 | 625,939 | 5,850,284 | 4,998,656 |
| 492 | B | 165,645 | 294,824 | 295,561 | 920,763 | 5,852,319 | 4,998,656 |
| 492 | C | 198,711 | 0 | 230,316 | 692,245 | 7,563,448 | 6,316,544 |
| 492 | D | 198,711 | 327,655 | 295,850 | 1,019,900 | 7,563,448 | 6,316,544 |
| Unary 256 | AB | 199,952 | 0 | 100,236 | 370,361 | 270,902 | 207,302 |
| Unary 256 | CD | 199,434 | 0 | 67,080 | 336,427 | 291,574 | 227,974 |
| Unary 512 | AB | 793,104 | 0 | 397,068 | 1,461,561 | 541,238 | 414,150 |
| Unary 512 | CD | 792,074 | 0 | 265,224 | 1,328,171 | 582,390 | 455,302 |
| Unary 1,024 | AB | 3,159,056 | 0 | 1,580,556 | 5,806,649 | 1,081,910 | 827,846 |
| Unary 1,024 | CD | 3,157,002 | 0 | 1,054,728 | 5,277,739 | 1,164,022 | 909,958 |
| Private 12 | AC | 25,493 | 0 | 24,915 | 83,301 | 1,575,444 | 1,190,336 |
| Private 12 | BD | 923 | 9 | 373 | 1,440 | 11,972 | 10,096 |
| Private 24 | AC | 99,541 | 0 | 131,516 | 444,198 | 7,554,580 | 6,047,168 |
| Private 24 | BD | 3,563 | 9 | 1,171 | 4,998 | 23,392 | 19,760 |

Identities did not reduce classification work on any family. The two
chains that now commit already incurred zero classification work.
The explicit-pin case spent more because it reached another level.
At 1,024 independent definitions, D removed 1,027 physical unions compared
with B, but planning still exceeded three million visits. Retaining
direct joins increased native capacity by 82,112 bytes. Doubling independent
definitions still roughly quadrupled work.

### Ordinary Wetware Cells

All 40 graph runs matched native outcomes, levels and work charges.
Each uses a fresh [Cell](../../tests/glia_parser.rs). The
[probe](../../tests/glia/parser/src/main.rs) samples peak requested bytes
including the input, plus linear memory pages before response formatting
and parser retries. Retained bytes measure the graph alone after commit
or rollback. Fuel lower bounds cover the whole request including retries.
The component includes all four policies and controls.
At 1,024 unary definitions, D retained 98,416 bytes more than B.
The full exterior scan still dominates the planning visit count.

| Control | Mode | Fuel lower bound | Pages | Peak bytes | Retained bytes |
|---|---|---:|---:|---:|---:|
| 867 | A | 135,647,302 | 97 | 5,050,430 | 4,214,736 |
| 867 | B | 209,242,766 | 108 | 5,050,430 | 4,214,736 |
| 867 | C | 135,650,956 | 97 | 5,050,766 | 4,215,072 |
| 867 | D | 209,246,420 | 108 | 5,050,766 | 4,215,072 |
| 348 | A | 98,208,242 | 78 | 3,745,922 | 3,029,248 |
| 348 | B | 131,849,390 | 78 | 3,745,922 | 3,029,248 |
| 348 | C | 98,211,247 | 78 | 3,746,258 | 3,029,584 |
| 348 | D | 131,852,395 | 78 | 3,746,258 | 3,029,584 |
| 364 | A | 121,433,261 | 73 | 3,233,319 | 2,371,456 |
| 364 | B | 121,433,267 | 73 | 3,233,319 | 2,371,456 |
| 364 | C | 1,291,423 | 17 | 28,391 | 15,046 |
| 364 | D | 1,291,429 | 17 | 28,391 | 15,046 |
| 392 | A | 70,109,675 | 73 | 2,846,034 | 1,882,368 |
| 392 | B | 70,109,681 | 73 | 2,846,034 | 1,882,368 |
| 392 | C | 979,731 | 18 | 37,290 | 26,155 |
| 392 | D | 979,737 | 18 | 37,290 | 26,155 |
| 492 | A | 150,466,807 | 87 | 3,696,176 | 3,293,056 |
| 492 | B | 250,089,941 | 99 | 4,154,915 | 3,293,056 |
| 492 | C | 179,686,220 | 122 | 5,079,228 | 4,217,344 |
| 492 | D | 293,221,217 | 122 | 5,079,249 | 4,217,344 |
| Unary 256 | A | 90,508,449 | 21 | 219,550 | 164,134 |
| Unary 256 | B | 90,508,455 | 21 | 219,550 | 164,134 |
| Unary 256 | C | 89,291,791 | 21 | 244,238 | 188,822 |
| Unary 256 | D | 89,291,797 | 21 | 244,238 | 188,822 |
| Unary 512 | A | 355,219,954 | 25 | 430,494 | 327,974 |
| Unary 512 | B | 355,219,960 | 25 | 430,494 | 327,974 |
| Unary 512 | C | 350,607,850 | 26 | 479,758 | 377,238 |
| Unary 512 | D | 350,607,856 | 26 | 479,758 | 377,238 |
| Unary 1,024 | A | 1,407,436,964 | 33 | 852,383 | 655,654 |
| Unary 1,024 | B | 1,407,436,970 | 33 | 852,383 | 655,654 |
| Unary 1,024 | C | 1,389,851,752 | 33 | 950,799 | 754,070 |
| Unary 1,024 | D | 1,389,851,758 | 33 | 950,799 | 754,070 |
| Private 12 | AC | 18,378,752 | 37 | 992,157 | 762,688 |
| Private 12 | BD | 561,866 | 17 | 18,381 | 8,304 |
| Private 24 | AC | 105,696,987 | 121 | 5,070,749 | 3,948,352 |
| Private 24 | BD | 1,692,918 | 17 | 28,137 | 16,304 |

## Validation and replay

On ARM64 macOS, 98 native tests, one doctest, 35 structural fixtures and
91 ordinary Cell cases passed. The mixed Cell case exercised failed
allocation, stale operands, a work cutoff, same-graph recovery, nested
aliases, factoring, joins and a selected pin. It charged 256 units, with
a fuel lower bound of 163,089, 17 pages and 12,760 peak requested bytes.
The probe grew from 244,270 to 263,476 bytes including the harness changes.
The final SHA-256 was
`a95721428d1da11faf65f898d69afcb2e68b8a30e62e45173c0662eb7920a334`.

Run the full replay from the repository root with the pinned SDK and
`wasm-tools`. See [the boundary and diagnostic controls](effects.md#exact-union-identities-2c4)
and [occurrence storage](schemes.md#logical-joins-and-physical-rows-2c4).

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

At 1,024 independent definitions, D retained 98,416 more bytes in the
Cell than B. The fuel lower bound fell by about 1.25%. Source checking
and whole-compiler memory remain unqualified. Repeated pins and connected
witnesses still need separate evaluation in 2c.5. Quadratic planning
remains for 2c.6.

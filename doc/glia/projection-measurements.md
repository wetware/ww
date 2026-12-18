# Connected private witnesses, checkpoint 2c.5a

These are the 2c.5a measurements. The [2c.5b.1 campaign](prefix-measurements.md)
adds mode H for ordered covering prefixes. To reproduce the 2c.5a
policy today, use mode E (`Graph::summarizing()`).

The [867-byte graph](../../glia/frontend/tests/fixtures/residual15.glia)
completed level 15 in the native frontend and an ordinary Wetware P3
Cell. [Bounded projection](schemes.md#connected-private-witnesses-2c5a)
used 187 rows, 122 physical equalities and 16,563 of 2,097,152 work
units. The 2c.4 policy exhausted 65,536 rows in the first call at
level 13. Both measurements include the entire declaration history.

At 2c.5a, `Graph::default()` enabled bounded projection after factoring.
The same build with only factoring and identities retains the level 13
failure. Projection kept the successful cases, added at most 209 charged
units on any other fixture, and preserved the tested joint relations
and source evidence.

Under that policy the 348-byte and 492-byte controls hit `RowLimit` at
levels 6 and 16. Planning still scales quadratically on the independent
unary definitions (2c.6).
The fixtures use hand-built judgments. Production qualification remains
open, including integrated source inference and end-to-end P3 resources.

## Replay

The engineering base was
[`10f78063`](https://github.com/wetware/ww/commit/10f780639f91b91408d72576113a4f9f1a31c869),
the merge of [2c.4](https://github.com/wetware/ww/pull/1074).
[Integration Fast CI passed](https://github.com/wetware/ww/actions/runs/50313366721).
From the repository root with the [Cell prerequisites](parser.md#replay)
and Python 3, run the complete measurement campaign with one command.

```sh
python3 tests/glia/measure.py > projection.csv
```

The [script](../../tests/glia/measure.py) runs the native matrix serially,
builds the component and runs the ordinary Cell suite. It checks the
50 unique pairs for agreement on outcome, level, physical counts and
all graph counters before writing CSV. No stored results are inputs.
The [native harness](../../glia/frontend/tests/factoring_metrics.rs)
also parses the fixtures. Both probes construct the same
[judgments](../../glia/frontend/tests/fixtures/families.rs) on a fresh
graph per case. The 867-byte and 348-byte controls each use 2,097,152
units. All other cases use 8,000,000. No graph limit changed.

| Mode | Graph | Construction |
|---|---|---|
| A | `Graph::reference()` | Raw unions |
| B | `Graph::factoring()` | Raw unions |
| C | `Graph::reference()` | Checked joins |
| D | `Graph::factoring()` | Checked joins |
| E | `Graph::default()` | Checked joins |

The tables compare A, D and E in the same build. The CSV includes
B and C. Grouped letters mean identical results. D uses the 2c.4
policy, including binary constraint endpoints. It shares the new
metadata layout with E. Relative to the [2c.4 build](union-measurements.md),
the 1,024-definition Cell retained 8,192 additional bytes in both
D and E from four more bytes per allocated binding. It used 34 pages
instead of 33. Probe size includes the extra controls and reporting.

## Default policy comparison

A fresh campaign on
[`32a5cf22`](https://github.com/wetware/ww/commit/32a5cf22a0bed8e7ff1781f09c76ef977bd52224)
reproduced the previous 50-row CSV byte for byte. After enabling projection
by default, every corresponding row retained its outcome, failure location,
graph counters, charged work, requested memory, retained memory and page
count. The probe shrank from 281,834 to 281,808 bytes. Fuel lower bounds
changed by −199 to +12,372 units. The 867-byte E case changed from
2,936,438 to 2,936,346. The tables below use the new build.

The [shared policy selector](../../glia/frontend/tests/fixtures/measure.rs)
sets replay independently of union construction. On the 867-byte graph,
A and C skipped classification. B and D each charged 278,366 units for
classification and zero for projection. E installed 16 summaries with
no fallback. The [direct constructor test](../../glia/frontend/tests/factoring_metrics.rs)
bypasses the selector and checks that the default commits the full
chain with a summary at every level and retained derivation evidence.

## Counting rules

Count logical calls, joins and obligations from the fan-out of completed
uses. In the 867-byte chain, the leaf has two equations. Each wrapper
adds four equations to twice its predecessor's logical count. Sum all
declarations, including completed calls in a failed declaration.
Physical counts include partially built calls before rollback. Failed
call is one-based within the level, or zero on success. Exhaustion is
a resource outcome. It gives no semantic verdict.

Omissions count original slots or equations skipped during direct
replay. A summary replaces a block. Its new unions and equalities
count as physical work. Fallbacks count declined attempts after
classification, including plans already factored. Empty plans make
no attempt. Replay work includes substitutions and types for projected
instances. Construction work includes unsuccessful attempts. Planning
counts visits. Classification counts charges. Scratch counts initialized
dense table entries, including the 40 projection edges and 27 absence
entries per seed when applicable. These categories overlap. Work
reports the total debit, including solving.

Native peak requested bytes include overlapping buffers during growth
and exclude parsing. Cell peak includes input before response formatting
and parser retries. Retained bytes measure graph capacity after commit
or rollback. The allocation counters exclude stack, fragmentation and
allocator overhead. Pages are 64 KiB each. Fuel lower bounds include
the entire Cell request and counter output. See the [host harness](../../tests/glia_parser.rs)
and [probe](../../tests/glia/parser/src/main.rs).

### Logical occurrences and obligations

| Control | Mode | Outcome | Level | Failed call | Direct uses | Logical calls | Direct joins | Logical joins | Logical equations |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|
| 867 | AD | `RowLimit` | 13 | 1 | 24 | 16,356 | 2 | 16,382 | 49,094 |
| 867 | E | Commit | 15 | 0 | 30 | 131,038 | 2 | 131,070 | 393,146 |
| 348 | ADE | `RowLimit` | 6 | 2 | 26 | 8,781 | 4 | 28,124 | 24,593 |
| 364 | A | `RowLimit` | 15 | 1 | 28 | 65,504 | 28 | 65,504 | 0 |
| 364 | DE | Commit | 15 | 0 | 29 | 98,271 | 30 | 98,272 | 0 |
| 392 | A | `RowLimit` | 3 | 21 | 84 | 22,228 | 66 | 65,282 | 0 |
| 392 | DE | Commit | 4 | 0 | 96 | 34,912 | 99 | 102,563 | 0 |
| 492 | A | `RowLimit` | 15 | 1 | 28 | 65,504 | 28 | 65,504 | 32,752 |
| 492 | DE | `RowLimit` | 16 | 1 | 30 | 131,038 | 30 | 131,038 | 65,519 |
| Private 12 | ADE | Commit | 12 | 0 | 24 | 16,356 | 0 | 0 | 8,191 |
| Private 24 | A | `RowLimit` | 15 | 2 | 29 | 98,271 | 0 | 0 | 49,151 |
| Private 24 | DE | Commit | 24 | 0 | 48 | 67,108,812 | 0 | 0 | 33,554,431 |
| Unary 256 | ADE | Commit | 256 | 0 | 1 | 1 | 258 | 259 | 0 |
| Unary 512 | ADE | Commit | 512 | 0 | 1 | 1 | 514 | 515 | 0 |
| Unary 1,024 | ADE | Commit | 1,024 | 0 | 1 | 1 | 1,026 | 1,027 | 0 |

### Physical storage

| Control | Mode | Rows | Unions | Equalities | Unknowns | Omitted unknowns | Omitted rows | Omitted equalities |
|---|---|---:|---:|---:|---:|---:|---:|---:|
| 867 | AD | 65,536 | 18,726 | 49,094 | 46,808 | 0 | 0 | 0 |
| 867 | E | 187 | 92 | 122 | 93 | 114 | 286 | 228 |
| 348 | ADE | 65,536 | 38,831 | 24,593 | 26,703 | 0 | 0 | 0 |
| 364 | A | 65,536 | 65,535 | 0 | 0 | 0 | 0 | 0 |
| 364 | DE | 2 | 0 | 0 | 0 | 0 | 0 | 0 |
| 392 | A | 65,536 | 65,534 | 0 | 0 | 0 | 0 | 0 |
| 392 | DE | 3 | 0 | 0 | 0 | 0 | 0 | 0 |
| 492 | A | 65,536 | 65,521 | 32,752 | 0 | 0 | 0 | 0 |
| 492 | DE | 65,536 | 65,520 | 65,519 | 0 | 0 | 0 | 0 |
| Private 12 | A | 8,193 | 0 | 8,191 | 8,191 | 0 | 0 | 0 |
| Private 12 | DE | 3 | 0 | 1 | 1 | 2 | 2 | 2 |
| Private 24 | A | 65,536 | 0 | 49,151 | 65,534 | 0 | 0 | 0 |
| Private 24 | DE | 3 | 0 | 1 | 1 | 2 | 2 | 2 |
| Unary 256 | A | 261 | 259 | 0 | 0 | 0 | 0 | 0 |
| Unary 256 | DE | 2 | 0 | 0 | 0 | 0 | 0 | 0 |
| Unary 512 | A | 517 | 515 | 0 | 0 | 0 | 0 | 0 |
| Unary 512 | DE | 2 | 0 | 0 | 0 | 0 | 0 | 0 |
| Unary 1,024 | A | 1,029 | 1,027 | 0 | 0 | 0 | 0 | 0 |
| Unary 1,024 | DE | 2 | 0 | 0 | 0 | 0 | 0 | 0 |

### Summary construction and replay

| Control | Mode | Summaries | Max interface | Fallbacks | Construction work | Replay work |
|---|---|---:|---:|---:|---:|---:|
| 867 | E | 16 | 3 | 0 | 7,622 | 1,424 |
| 348 | E | 0 | 0 | 6 | 49 | 0 |
| 364 | E | 0 | 0 | 0 | 0 | 0 |
| 392 | E | 0 | 0 | 0 | 0 | 0 |
| 492 | E | 0 | 0 | 15 | 209 | 0 |
| Private 12 | E | 0 | 0 | 1 | 1 | 0 |
| Private 24 | E | 0 | 0 | 1 | 1 | 0 |
| Unary 256 | E | 0 | 0 | 0 | 0 | 0 |
| Unary 512 | E | 0 | 0 | 0 | 0 | 0 |
| Unary 1,024 | E | 0 | 0 | 0 | 0 | 0 |

### Native execution

| Control | Mode | Planning | Classification | Scratch | Work | Peak bytes | Retained bytes |
|---|---|---:|---:|---:|---:|---:|---:|
| 867 | A | 165,515 | 0 | 201,030 | 604,234 | 7,534,342 | 6,313,632 |
| 867 | D | 165,515 | 278,366 | 258,342 | 882,602 | 7,534,726 | 6,314,016 |
| 867 | E | 3,278 | 896 | 6,258 | 16,563 | 61,210 | 37,510 |
| 348 | A | 66,954 | 0 | 101,946 | 351,090 | 5,899,516 | 4,734,336 |
| 348 | D | 66,954 | 119,114 | 128,308 | 470,208 | 5,899,900 | 4,734,720 |
| 348 | E | 66,954 | 119,114 | 128,308 | 470,257 | 5,899,900 | 4,734,720 |
| 364 | A | 132,865 | 0 | 229,911 | 560,274 | 5,192,864 | 3,683,840 |
| 364 | DE | 2,125 | 0 | 964 | 4,204 | 22,320 | 17,254 |
| 392 | A | 6,576 | 0 | 73,640 | 214,857 | 4,806,813 | 3,195,984 |
| 392 | DE | 872 | 0 | 2,610 | 4,249 | 34,885 | 30,923 |
| 492 | A | 165,645 | 0 | 230,043 | 625,939 | 5,850,284 | 4,998,656 |
| 492 | D | 198,711 | 327,655 | 295,850 | 1,019,900 | 7,563,448 | 6,316,544 |
| 492 | E | 198,711 | 327,655 | 295,850 | 1,020,109 | 7,563,448 | 6,316,544 |
| Private 12 | A | 25,493 | 0 | 24,915 | 83,301 | 1,575,444 | 1,190,336 |
| Private 12 | D | 923 | 9 | 373 | 1,440 | 11,972 | 10,096 |
| Private 12 | E | 923 | 9 | 373 | 1,441 | 11,972 | 10,096 |
| Private 24 | A | 99,541 | 0 | 131,516 | 444,198 | 7,554,580 | 6,047,168 |
| Private 24 | D | 3,563 | 9 | 1,171 | 4,998 | 23,392 | 19,760 |
| Private 24 | E | 3,563 | 9 | 1,171 | 4,999 | 23,392 | 19,760 |
| Unary 256 | A | 199,952 | 0 | 100,236 | 370,361 | 270,902 | 207,302 |
| Unary 256 | DE | 199,434 | 0 | 67,080 | 336,427 | 291,574 | 227,974 |
| Unary 512 | A | 793,104 | 0 | 397,068 | 1,461,561 | 541,238 | 414,150 |
| Unary 512 | DE | 792,074 | 0 | 265,224 | 1,328,171 | 582,390 | 455,302 |
| Unary 1,024 | A | 3,159,056 | 0 | 1,580,556 | 5,806,649 | 1,081,910 | 827,846 |
| Unary 1,024 | DE | 3,157,002 | 0 | 1,054,728 | 5,277,739 | 1,164,022 | 909,958 |

### Ordinary P3 Cells

| Control | Mode | Fuel lower bound | Pages | Peak bytes | Retained bytes |
|---|---|---:|---:|---:|---:|
| 867 | A | 138,490,954 | 97 | 5,050,494 | 4,214,800 |
| 867 | D | 212,303,761 | 108 | 5,050,830 | 4,215,136 |
| 867 | E | 2,936,346 | 18 | 53,710 | 29,126 |
| 348 | A | 102,196,226 | 78 | 3,745,954 | 3,029,280 |
| 348 | D | 135,963,795 | 78 | 3,746,290 | 3,029,616 |
| 348 | E | 135,964,496 | 78 | 3,746,290 | 3,029,616 |
| 364 | A | 127,225,429 | 73 | 3,233,383 | 2,371,520 |
| 364 | D | 1,318,414 | 17 | 28,455 | 15,110 |
| 364 | E | 1,318,341 | 17 | 28,455 | 15,110 |
| 392 | A | 75,789,165 | 73 | 2,846,050 | 1,882,384 |
| 392 | D | 1,025,046 | 18 | 37,306 | 26,187 |
| 392 | E | 1,024,973 | 18 | 37,306 | 26,187 |
| 492 | A | 157,010,300 | 87 | 3,696,240 | 3,293,120 |
| 492 | D | 300,848,657 | 122 | 5,079,313 | 4,217,408 |
| 492 | E | 300,850,840 | 122 | 5,079,313 | 4,217,408 |
| Private 12 | A | 18,599,745 | 37 | 992,221 | 762,752 |
| Private 12 | D | 586,668 | 17 | 18,445 | 8,368 |
| Private 12 | E | 586,726 | 17 | 18,445 | 8,368 |
| Private 24 | A | 106,918,394 | 121 | 5,070,813 | 3,948,416 |
| Private 24 | D | 1,723,850 | 17 | 28,265 | 16,432 |
| Private 24 | E | 1,723,908 | 17 | 28,265 | 16,432 |
| Unary 256 | A | 90,536,323 | 21 | 222,622 | 166,182 |
| Unary 256 | D | 89,316,227 | 21 | 247,310 | 190,870 |
| Unary 256 | E | 89,316,154 | 21 | 247,310 | 190,870 |
| Unary 512 | A | 355,255,945 | 25 | 436,638 | 332,070 |
| Unary 512 | D | 350,637,168 | 26 | 485,902 | 381,334 |
| Unary 512 | E | 350,637,095 | 26 | 485,902 | 381,334 |
| Unary 1,024 | A | 1,407,621,469 | 33 | 864,671 | 663,846 |
| Unary 1,024 | D | 1,389,890,995 | 34 | 963,087 | 762,262 |
| Unary 1,024 | E | 1,389,890,922 | 34 | 963,087 | 762,262 |

The probe occupied 281,808 bytes with SHA-256 `fb0881861a284cb35701f5a2c544c5be1893452798785128837e719591701afb`.

## Correctness and recovery

The [finite oracle](../../glia/frontend/tests/summary_oracle.rs)
enumerates the private set independently for all 5,565 unordered pairs
of nonreflexive union equations over A, B, H and O, allowing repeated
equations. Each of A, D and E admitted 49,276 and rejected 39,764 of
89,040 two-label assignments. E projected 3,636 shapes. The oracle
also checks each projected inclusion using only its recorded premises,
with all eight bit assignments to A, B and O. A second typed label
appears after instantiation. The residual checks include 64 valuations
of A, B and O, independent uses through two wrappers and an alias, older
operands and captures discovered after refinement.

The [scheme oracle](../../glia/frontend/tests/scheme_oracle.rs)
compared all five policies over the existing 1,807 classes and four
encodings. All 252,844 decisions agreed, including the mandatory roots
of 94,780 rejections after normalizing instance IDs. Those declarations
contain a separate pin and exercise fallback. The new oracle tests
active projection. See [conflict controls](effects.md#derived-inclusions-2c5a)
and [nested correspondence](../../glia/frontend/tests/projection.rs).
The 15-level test follows one path and checks both child uses at each
level. A pinned wrapper retains the selected pin and the child proof.

The [allocation tests](../../glia/frontend/tests/conflict_allocation.rs)
failed each of 31 requests in turn and each work allowance below 469
units. Every trial rolled back and retried on the same graph with the
exact successful budget. Separate conflict trials exhausted optional
work and injected allocation failures after admission. The first step,
typed label, required operation, current site and prior pin survived.
The Cell projection control checked a two-premise conflict, discarded
instance, retry with an additional effect in B and removed witness.

On ARM64 macOS, 108 native tests, one doctest, 35 structural fixtures
and 102 ordinary Cell cases passed. The campaign above includes the
Cell cases. Additional validation used these commands.

```sh
cargo fmt --all -- --check
python3 tests/glia/conformance/validate.py
cargo clippy --locked -p glia-frontend -p glia-parser-probe --all-targets -- -D warnings
cargo clippy --locked -p ww --test glia_parser -- -D warnings
cargo test --locked -p glia-frontend -- --include-ignored --nocapture
cargo +nightly-2026-08-30 build --locked -p glia-frontend --lib --target wasm32-wasip3 -Zbuild-std=std,panic_abort
cargo +nightly-2026-08-30 rustc --locked -p glia-frontend --lib --target wasm32-wasip3 -Zbuild-std=std,panic_abort -- -Zprint-type-sizes
```

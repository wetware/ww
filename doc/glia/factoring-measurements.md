# Private-component factoring measurements

Only the synthetic private chain reduced replay. The 867-byte and 348-byte
controls still exhausted 65,536 rows. Both connect hidden unknowns to
public arguments. Classifying those components added work. Production
resource qualification remains open.

## Replay

From the repository root with Rust 1.99.1 and the [Cell prerequisites](effects.md#verification-and-replay), run

```sh
cargo test --locked -p glia-frontend --test factoring_metrics -- --nocapture --test-threads=1
make test-glia-parser
wc -c target/glia/parser.wasm
```

[Native tests](../../glia/frontend/tests/factoring_metrics.rs) parse the
five fixed inputs and generate the three unary inputs. The native tests and
the ordinary Cell supply [the same hand-built judgments](../../glia/frontend/tests/fixtures/families.rs)
to the graph. The original comparison used full replay and factoring
on fresh graphs with the same work allowance. Use `Graph::reference()`
and `Graph::factoring()` to select those policies after 2c.5a.
Neither harness infers judgments from syntax or runs the source program.

- [867 bytes](../../glia/frontend/tests/fixtures/residual15.glia) and
  [348 bytes](../../glia/frontend/tests/fixtures/pin348.glia) use the
  original staged callback graphs and a 2,097,152-unit allowance.
  Each layer uses the preceding binding twice or five times respectively.
- [364 bytes](../../glia/frontend/tests/fixtures/neutral364.glia),
  [392 bytes](../../glia/frontend/tests/fixtures/input392.glia) and
  [492 bytes](../../glia/frontend/tests/fixtures/pinned492.glia) reproduce
  Lincoln's neutral, input-effect and explicitly pinned chains. The first
  and third double calls. The second nests 32 calls per layer.
  The unary cases define `tokN x = x + N` independently and use `tok1`
  once. All include the final command if checking reaches it. These cases
  preserve all joins, including empty operands. On the engineering base
  `02c52d33`, graph work matched Lincoln's experimental caller in all six.
- Private depth D uses a leaf declaration with one unknown and one explicit
  pin, disconnected from its arrow. Each subsequent declaration instantiates
  the preceding one twice. All controls except 867 and 348 use 8,000,000
  units.

## Native results

Pairs give reference / factored results. A single value applies to both.
The level starts at zero. Counts include partial construction before
rollback. Each failed case stopped inside `instantiate` at `RowLimit`.
No source verdict follows. The neutral case reached the call from `main`.

| Control | Last level | Completed calls to `instantiate` | Physical rows | Physical equalities | Outcome |
|---|---:|---:|---:|---:|---|
| 867 | 13 | 24 | 65,536 | 49,094 | Limit |
| 348 | 6 | 26 | 65,536 | 24,593 | Limit |
| 364 | 15 | 28 | 65,536 | 0 | Limit |
| 392 | 3 | 84 | 65,536 | 0 | Limit |
| 492 | 15 | 28 | 65,536 | 32,752 | Limit |
| Unary N | N | 1 | N + 5 | 0 | Commit |
| Private 12 | 12 | 24 | 8,193 / 3 | 8,191 / 1 | Commit |
| Private 24 | 15 / 24 | 29 / 48 | 65,536 / 3 | 49,151 / 1 | Limit / Commit |

The eight Lincoln cases skipped zero rows and zero equations. Each physical
equation represents one logical obligation. The completed call counts
follow the fan-out through the last successful replay. The counts for 867 include
9,363 copies of the hidden witness `h`. The 348 case includes 2,429
copies of the hidden `c`. To reconstruct those counts, start with the row
order `a b h union union` or `a b union union union union`. Prefix each
new layer with `a b` or `a b c`, followed by two or five copies of the
preceding layer. Concatenate layers and stop after 65,534 entries. The
other two physical rows hold fixed sets.

The private chain has `2^D` logical pins in the last declaration. Summing
across declarations gives 8,191 at depth 12 and 33,554,431 at depth 24.
Each has one logical witness per pin. Factoring retains the original
witness and pin. The two direct uses of the leaf omit two physical
witnesses and two equations. The remaining uses reference the nested
uses without expanding the omitted records. The test compares peak
requests at both depths, including correspondence storage.

Planning counts older type roots, type walk visits, row scans and equality
visits. Classification counts charged work, including component table
initialization. Scratch counts entries initialized in dense planning,
classification and replay tables. These columns overlap. Work gives the
total charge through commit or rollback.

| Control | Planning | Classification | Scratch | Work |
|---|---:|---:|---:|---:|
| 867 | 165,515 | 0 / 278,366 | 201,030 / 258,342 | 604,234 / 882,600 |
| 348 | 66,954 | 0 / 119,114 | 101,946 / 128,308 | 351,090 / 470,204 |
| 364 | 132,865 | 0 | 229,911 | 560,274 |
| 392 | 6,576 | 0 | 73,640 | 214,857 |
| 492 | 165,645 | 0 / 294,824 | 230,043 / 295,561 | 625,939 / 920,763 |
| Unary 256 | 199,952 | 0 | 100,236 | 370,361 |
| Unary 512 | 793,104 | 0 | 397,068 | 1,461,561 |
| Unary 1,024 | 3,159,056 | 0 | 1,580,556 | 5,806,649 |
| Private 12 | 25,493 / 923 | 0 / 9 | 24,915 / 373 | 83,301 / 1,440 |
| Private 24 | 99,541 / 3,563 | 0 / 9 | 131,516 / 1,171 | 444,198 / 4,998 |

The [test allocator](../../glia/frontend/tests/factoring_metrics.rs)
counts requested heap bytes on ARM64 macOS. Peak includes simultaneous
old and new buffers during growth. Retained counts graph capacities
immediately after commit or rollback. The interval excludes parsing,
stack, allocator overhead and fragmentation.

| Control | Peak bytes | Retained bytes |
|---|---:|---:|
| 867 | 7,534,214 | 6,313,504 |
| 348 | 5,899,452 | 4,734,272 |
| 364 | 5,192,736 | 3,683,712 |
| 392 | 4,806,781 | 3,195,952 |
| 492 | 5,850,156 / 5,852,191 | 4,998,528 |
| Unary 256 | 264,758 | 203,206 |
| Unary 512 | 528,950 | 405,958 |
| Unary 1,024 | 1,057,334 | 811,462 |
| Private 12 | 1,575,316 / 11,844 | 1,190,208 / 9,968 |
| Private 24 | 7,554,452 / 23,136 | 6,047,040 / 19,504 |

Both modes carry the new plan layout. At 1,024 unary definitions the
graph retained 762,310 bytes on `02c52d33`. The 49,152-byte increase
equals 24 bytes per binding across a capacity of 2,048. The full exterior
scan still dominates the work for independent definitions.

## Ordinary Wetware Cells

The [harness](../../tests/glia_parser.rs) starts a fresh ordinary Cell
for each graph and submits the fixture name. Graph work, levels and outcomes
matched the native runs. The [probe](../../tests/glia/parser/src/main.rs)
samples peak requested bytes and linear memory pages before response
formatting and parser retries. Peak includes input. Retained bytes measure
the graph alone immediately after commit or rollback. Fuel lower bounds
cover the entire request, including the retries. They exclude component
compilation and source inference.

| Control | Fuel lower bound | Pages | Peak bytes | Retained bytes |
|---|---:|---:|---:|---:|
| 867 | 131,463,678 / 205,059,155 | 97 / 108 | 5,050,302 | 4,214,608 |
| 348 | 94,667,925 / 128,309,079 | 78 | 3,745,858 | 3,029,184 |
| 364 | 118,412,824 / 118,412,830 | 73 | 3,233,191 | 2,371,328 |
| 392 | 67,088,238 / 67,088,244 | 73 | 2,846,002 | 1,882,336 |
| 492 | 146,103,910 / 245,727,058 | 87 / 99 | 3,696,048 / 4,154,787 | 3,292,928 |
| Unary 256 | 90,483,526 / 90,483,532 | 21 | 213,406 | 160,038 |
| Unary 512 | 355,217,752 / 355,217,758 | 25 | 418,206 | 319,782 |
| Unary 1,024 | 1,407,211,305 / 1,407,211,311 | 32 | 827,807 | 639,270 |
| Private 12 | 17,812,287 / 560,408 | 37 / 17 | 992,029 / 18,253 | 762,560 / 8,176 |
| Private 24 | 101,845,438 / 1,690,500 | 121 / 17 | 5,070,621 / 27,881 | 3,948,224 / 16,048 |

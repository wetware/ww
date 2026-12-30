# Glia parser qualification

Use the generated parser for the [first-command grammar](frontend-contract.md).
This recommendation covers one parse at a time under the profile below.
The frontend Cell still needs a budget for the complete compiler.

[Cargo](../../glia/frontend/Cargo.toml) pins LALRPOP and lalrpop-util to
0.23.2 without default features. Only the build host generates tables.
Conflicts fail the build. The guest depends only on lalrpop-util and the
standard library. Keep the existing lexer and parse-local arena.

- [File and phrase](../../glia/frontend/src/grammar.lalrpop) share a start
  symbol and a synthetic mode token. The [prelude](../../glia/frontend/src/prelude.lalrpop)
  has separate tables so the large operation syntax stays off the expression stack.
- The lexer consumes the entire digit-led word. The parser validates the
  radix and separator placement before accumulating the magnitude. A bare
  integer can absorb the innermost minus. In `-2147483648 x`, application
  binds first. Standalone syntax checks enforce the `i32` range in lookahead.
  The command checker and shell use contextual range checking instead.
- [The parser](../../glia/frontend/src/parser.rs) maps expected terminals to
  Glia expectations. Recovery is off. File and phrase views borrow their
  owner. Traverse children iteratively. Dropping partial and complete trees
  releases flat tables, independent of syntax depth.

## Operating envelope

The [encoded component limit](../../crates/cell/src/sched.rs) and
[stage transfer limit](../../glia/stdio/src/lib.rs) are each 8 MiB.
The [driver](../../glia/driver/src/lib.rs) retains 16 KiB of diagnostics.
The [Engine](../../crates/cell/src/engine.rs) and
[Store](../../crates/cell/src/proc.rs) provide no guaranteed guest heap.
Memory32 addressing and virtual reservations do not establish available RAM.

The qualification guest starts with 17 pages and caps its single linear
memory at 2,048 pages (128 MiB). The host test checks the encoded maximum.
This is a proposed deployment profile, local to the probe. Allocate up to
64 MiB for parser requests including input, leave 32 MiB for allocator
overhead, fragmentation and guest support, and reserve 32 MiB for later
work. These are planning allowances. Only the whole-memory maximum and
input limits are enforced. Qualify retained syntax, simultaneous inputs
and cumulative allocations again when integrating the checker and driver.

The pinned Rust guest uses a 1 MiB data stack inside linear memory.
The pinned Wasmtime fork (`07f22883`, `crates/wasmtime/src/config.rs`)
defaults to a separate 512 KiB Wasm execution stack within a 2 MiB async
stack. LR shifts and reductions loop on heap vectors. The grammar has no
recursive actions. Deep runs exercise the configured stacks without
measuring their peak usage.

## Per-input limits

Charge 4 MiB for source and lexemes. This permits 1,048,576 source bytes,
a second copy of all identifier bytes, and two more source-sized buffers
for ingress and growth. The library borrows a validated UTF-8 string.
The probe reads an exact length with one extra byte for boundary tests.
A future streaming caller must bound buffering before decoding. Reading
the entire 8 MiB stage first would require a new calculation.

Reserve at most 131,072 entries per LR stack. For T parser tokens the
initial state plus at most T shifts and T+1 empty reductions require at
most 2T+2 states and 2T+1 symbols. Reserve one mode token even for preludes.
This gives **65,534 source tokens**. The next doubling would put the
conservative prelude estimate above the 64 MiB parser allowance.
Both limits admit the medium and mixed controls. Neither counts nesting.

The [table regression test](../../glia/frontend/tests/lr_bound.rs) checks
all actions, including EOF, against the unmodified generator's simulated
reductions. Popping k symbols and pushing one changes length by 1−k.
Every zero-pop reduction must shift the same lookahead immediately or
accept at EOF. The combined grammar includes variant declarations, qualified patterns,
arbitrary tuples, recursive function groups and explicit visibility. The main table has 50 terminals
and two-byte state indices. The prelude has 12 terminals and one-byte
state indices. The lexer distinguishes angle brackets from multi-character
comparisons. `{case` keeps match bodies distinct from map literals.

Bootstrap `Some` groups an atom in argument position. A user declaration
can shadow `Some` and give it a different arity. For ambiguous applications
the file parser releases the bootstrap parse before applying ordinary
precedence when the file declares `Some`. A phrase can depend on an earlier
submission. Its parser retains both readings only for ambiguous applications.
The checker borrows the applicable reading without parsing again.
Each reading owns a separately allocated arena. A failed reservation
returns `AllocationFailure` before the caller receives the phrase.

The pinned `wasm32-wasip3` build reports 32-byte file/phrase symbols and
132-byte prelude symbols. A `ParsedPhrase` occupies 24 bytes and its
arena header occupies 68 bytes. A definition now occupies 60 bytes. A type header
occupies 68 bytes including the optional `opaque(eq)` span, a constructor
48 bytes and a spanned type term 52 bytes. A map entry occupies eight
bytes for two expression IDs. The expression arena stores the key and
value separately at 32 bytes per spanned node. A one-node string key
therefore uses 40 bytes including the entry, up from 24 bytes for the
inline key and value ID. These sizes exclude separately allocated buffers. The historical bounds
below omit the new tables, ambiguous local binders and alternative phrase
reading. Requalify the guest memory envelope before enabling the extended
profile for execution.

The test rejects recovery, unknown table forms and nonconstant gotos for
these actions. Only tests read private output. On upgrades recheck that
simulation and actual reductions use the same production lengths, the
runtime shifts once per token, and the sizes and growth rules below hold.

### Requested storage before variant declarations

For arithmetic round N up to 65,536 tokens. Sizes come from the pinned
`wasm32-wasip3` build. Rust's pinned `alloc/src/raw_vec/mod.rs` doubles
capacity on single pushes after the minimum allocation. A table with n
entries needs at most 3n+4 slots including old and new storage during
growth. For many small lists use 4n slots total, including the first
growth from one slot to four. LR vectors reach a power-of-two capacity
of at most 131,072 and can overlap their previous half-size allocation.

| Allocation | Bound including transient growth | MiB, rounded up |
|---|---|---:|
| Source, buffering and identifier text | 4 × 1 MiB | 4 |
| LR states and one diagnostic simulation copy | (196,608 + 3 × 131,072) indices | 1.13 file/phrase, 0.57 prelude |
| Diagnostic text and headers | At most 42 terminals of 32 bytes, vector growth and 48 Unicode scalars of excerpt | 0.02 |
| File/phrase LR triples | 196,608 × 36 bytes | 6.75 |
| Expressions | (6N+4) × 28 bytes | 10.51 |
| Names, patterns and groups together | (3N+4) × 40 bytes | 7.51 |
| Definitions | (N+4) × 60 bytes | 3.76 |
| Parameters, arguments, signs, infix terms, cases and roots | 4N × 20 bytes | 5 |
| Additional group and member IDs | 4N × 4 bytes | 1 |
| List operands and temporary list pattern IDs | 4N × 4 bytes | 1 |
| Map entries | 4N × 24 bytes | 6 |
| Prelude LR triples | 196,608 × 140 bytes | 26.25 |
| Operations | (3N/9 rounded up + 4) × 132 bytes | 2.76 |
| Effects | 4N × 48 bytes | 12 |

The first three rows apply to either parser. Files and phrases request
under 47 MiB. Preludes request under 46 MiB. The two tables never run
together. These bounds cover requested payloads, excluding allocator
metadata and inaccessible free space.

Charge each expression to its opening token, operator or keyword, plus
at most one application node per argument's first token. A definition
uses at least `let` or `and`, its binder and `=`. Names, patterns and
groups share a 40-byte slot. Charge each group to its `let` and each
additional member ID to its `and`. Charge each name to its first identifier and each pattern
to a distinct binder, literal, constructor or opening pair parenthesis.
Charge a list pattern's first cons to `[`, subsequent cons nodes to
commas and an implicit empty tail to `]`. Each list operand or temporary
pattern ID has a distinct opening bracket or comma in its enclosing list.
Each other sequence item has a distinct parameter, argument, sign, `case`,
binary operator, map entry or top-level `let` token. An operation needs nine tokens
and each effect needs an identifier. This accounting includes unfinished
lists and unreachable nodes after a failed reduction.

On syntax error the pinned runtime simulates each expected terminal in
sequence. Each copy of the state stack can grow by one entry before a
shift or acceptance. A copy can therefore overlap one doubled allocation.
The parser returns `SourceLimit` at the first scalar crossing the byte
boundary and `TokenLimit` at the first excess token requested. Earlier
syntax errors can win before that token. Syntax tables, lists and strings
use fallible reservations. A failed reservation returns `AllocationFailure`
at the relevant position without allocating an excerpt. LALRPOP's own
stack growth, expected-token simulation and diagnostic text still use
infallible allocation. Hard OOM, cancellation and fuel interruption can
terminate a Cell without a Glia diagnostic.

## Ordinary Cell measurements before variant declarations

The [opt-in guest](../../tests/glia/parser) measured 626,803 encoded bytes
on macOS ARM64 with the repository release profile. The
[host test](../../tests/glia_parser.rs) runs it in a fresh ordinary Cell
per case. All 1,177 cases passed. Each checks that requested live allocation
bytes return to the pre-parse count, parses all three entry points again
and waits for filesystem cleanup. The guest reports pages before reuse
and peak requested bytes through the first parse, including input and
overlapping buffers. Its allocator forwards to System and uses the default
allocate-copy-free reallocation. Actual in-place growth can cost less.

Fuel figures are lower bounds for the whole probe, including I/O and reuse.
The test grants 2 billion units with a 10 million per-epoch ceiling.
The [scheduler](../designs/fuel-scheduling.md) defaults to a 1 million
quantum. Executor limits can differ. This trial sets no production fuel
policy and establishes no worst-case fuel guarantee.

| Input | Fuel lower bound | Pages | Peak requested bytes |
|---|---:|---:|---:|
| M1 map | 459,534 | 18 | 14,188 |
| 119,700-byte medium file | 131,709,328 | 44 | 1,398,581 |
| 1,200 mixed helpers | 144,032,621 | 57 | 2,170,752 |
| 32,765 groups | 264,517,023 | 91 | 3,940,356 |
| 21,844 lambdas | 218,805,418 | 107 | 4,552,142 |
| File application at token limit | 281,802,820 | 140 | 5,677,375 |
| Phrase at both limits | 374,405,721 | 168 | 7,512,230 |
| 65,534 open groups at EOF | 134,934,049 | 91 | 3,743,742 |
| Unfinished nested initializers | 173,547,637 | 164 | 7,539,360 |
| Malformed definition after nested locals | 219,581,379 | 84 | 3,730,777 |

For comparison, the December 16 research candidate used the same metering
guest, cap and seven common inputs, without the original synthetic scope
walk. Its component measured 147,560 bytes. Median fuel lower bounds over
three runs increased 2.84% for medium and 3.25% for mixed. The largest
increase was 3.67% for lambdas. Inlining empty lists avoided retaining a
vector per open group. Reserving one initial slot per list kept lambda
peak requests equal to the candidate. Full compilation performance remains
with [#912](https://github.com/wetware/ww/issues/912).

## Replay

From the repository root use Rust 1.99.1, nightly-2026-08-30 with rust-src,
WASI SDK 34.0 and wasm-tools 1.258.0. Set `WASI_SDK_PATH` and `WASM_TOOLS`
as for `make test-glia-stage`.

```sh
python3 tests/glia/conformance/validate.py
cargo fmt --all -- --check
cargo clippy --locked -p glia-frontend -p glia-parser-probe --all-targets -- -D warnings
cargo clippy --locked -p ww --test glia_parser -- -D warnings
cargo test --locked -p glia-frontend -- --include-ignored
cargo +nightly-2026-08-30 build --locked -p glia-frontend --lib --target wasm32-wasip3 -Zbuild-std=std,panic_abort
make test-glia-parser
```

For layout review replace `build` in the nightly command with `rustc` and
append `-- -Zprint-type-sizes`. Inspect the two `__Symbol` layouts including
the enclosing location triples. Recheck the memory calculation on any
grammar, representation, generator, allocator or toolchain change.

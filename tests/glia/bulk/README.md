# Which stdout primitives should Glia ship?

**Recommend bulk-only stdout for review in [#1006](https://github.com/wetware/ww/issues/1006).**
Keep `IO::write_byte` as a source operation. Lower each call to one length-one
write. Provide a separate source operation for an explicit range when the
language supports buffers. The [v1 contract](../../../doc/glia/core-abi.md)
remains authoritative. This experiment supplies complete component WAT to
the assembler. The production builder still rejects v2.

| Choice | Byte and contiguous output | Memory and wiring | Cost for authors |
|---|---|---|---|
| Scalar only | One stream, transfer and completion per byte. Splitting a range introduces a failure point at each byte. | No app memory needed for byte literals. The adapter owns one page. A linear app buffer needs its own memory. | Smallest byte fixture. A library loop cannot remove stream overhead. |
| Scalar plus bulk | Select the scalar path for bytes and the range path for buffers. | A scalar-only app can omit memory imports. Mixed apps can share one memory and use a scalar wrapper with a reserved slot. | Two signatures, argument checks and lowering paths. Can preserve handwritten scalar callers. No separate mixed component timed. |
| Bulk only | One stream and completion per nonempty call. Send a large range in bounded transfers. Explicit byte loops still pay per byte. | Output apps import one memory used by both modules. No extra page for a byte. | Handwritten byte callers add a memory import and store. One transfer loop and failure contract. |

For a command printing ⚗️, the mixed design can use exactly the same six-byte
range as bulk-only. Its extra scalar import would help a frontend that cannot
import memory, or a program with a tight byte-write fuel budget. Reconsider
the mixed design if either becomes a shipping constraint. One-byte execution
times overlap here. The bulk command adds 169 encoded bytes for one byte
and its fuel lower bound exceeds the scalar charge. Compilation can dominate
small commands. This experiment does not establish a cold-start speedup.

## Proposed private profile

The builder creates one ordinary, unshared memory32 per output command with
the app's declared minimum (at least one standard page). Instantiate the memory
provider first, alias its memory for canonical operations, instantiate the
adapter, then supply both imports to the app. No cyclic import or public
memory export. Keep the existing no-start rule and entry tags. A unit-only
module exports `glia_main_v2` and needs neither memory nor adapter.

```wat
(module
  (import "glia.command.v2" "write" (func $send (param i32 i32) (result i32)))
  (import "glia.data.v2" "memory" (memory 1))
  (data (i32.const 32) "\e2\9a\97\ef\b8\8f")
  (func $write_byte (param $b i32) (result i32)
    ;; Check before narrowing unless the source Byte invariant proves the range.
    local.get $b i32.const 255 i32.gt_u if unreachable end
    i32.const 16 local.get $b i32.store8
    i32.const 16 i32.const 1 call $send)
  (func (export "glia_main_v2") (result i32)
    i32.const 255 call $write_byte if i32.const 1 return end
    i32.const 32 i32.const 6 call $send))
```

- The adapter reserves `[0,16)` for completion and wait records. The app owns
  the rest, including any byte slot. Treat offsets and lengths as unsigned.
  Require `ptr >= 16` and `u64(ptr) + u64(len) <= u64(memory.size) << 16`.
  Invalid arguments trap before output. A valid empty range returns 0 without
  opening a stream. The prefix is a layout convention within one command.
- The caller lends immutable bytes through return. The adapter allocates no
  payload buffer and sends at most 65,536 bytes per transfer. A positive
  completed count advances only over accepted bytes. Zero progress, excess
  count or non-completed status stops transfer. Close the writer, await and
  release the future on both paths. Return 0 only for full transfer and a
  successful completion. Return 1 for `WriteError` at this call, even if a
  prefix or the entire payload escaped. No retry or rollback. Cancellation
  tears down the Store. Traps and cancellation bypass typed recovery.
- Preserve left-to-right evaluation and every explicit call, including calls
  inside handlers. A library can encode text or stage opaque bytes before
  performing an explicit write. Never merge independent writes. Keep output,
  suspension and typed failure in the effect row.
- [#869](https://github.com/wetware/ww/issues/869#issuecomment-7316317322)
  qualified specific stack roots on an earlier engine. Its proposed packed
  GC arrays have no linear address. Root the source and copy into a bounded
  linear staging region when needed. For larger values, a library can issue
  sequential range calls, stopping at the first failure. Revisit one-stream
  semantics for such values before promising them. Qualify per-activation
  scratch or separate memory before allowing reentry during suspension.
  This test covers a single active caller and linear data only.

## Replay

From the repository root with the usual Glia P3 prerequisites, run

```sh
make glia-stage-fixtures
GLIA_BULK_PROBE=1 cargo test --locked -p ww --test glia_stage -- --ignored --nocapture
```

The existing stage test runs first. The probe saves WAT and Wasm in
`target/glia/`. Each `case` line gives path, payload bytes, component bytes,
stream creations, transfers and completion reads. Each `sample` gives repetition,
compile time, startup time, execution time (all ns), settled one-shot fuel
and terminal disposition. The compile value repeats for one image.

## Local measurements

Wetware `329a59f4` plus this probe, Wasmtime 48.0.11 fork `07f22883`,
Apple M5 Max, macOS ARM64, Rust 1.99.1, unoptimized host test profile.
The driver Cell wraps v1. The test substitutes the private v2 wiring.
Both use the same assembler Cell and independent encoding check.
Each image compiles once. Each invocation gets a fresh ordinary Cell on
the same ticked Engine with a 1 billion unit total and 10 million per epoch.
Both write to a concurrently drained 64 KiB Tokio duplex pipe. Check every
byte and status. A separate instrumented Cell replay asserts the three
operation counts at command return. These counts do not measure syscalls.

After one warmup per image, measure 51 runs each for 1 and 6 bytes, 11 for
256 and 4,096, 5 for 65,536 and 65,537, and 3 for 1 MiB. Run bulk first
at each size. Startup includes Cell construction and instantiation through
the initialization callback. Execution ends at command return, including
backpressure and host completion. Exclude teardown, final reader drain and
comparison. These are local command rates. A terminal, remote transport or
optimized host can give different results.

Payloads are FF, the encoded alembic, then repeating 00 through FF. The
two range benchmarks expand the same 256-byte seed with timed `memory.copy`
operations. The extra byte-loop control computes each byte from its index
and makes 4,096 separate length-one v2 calls. It does not stage a range.

| Path | Bytes | Wasm B | Compile ms | Startup µs | Execution µs, median (min–max) | MiB/s | Fuel |
|---|---:|---:|---:|---:|---:|---:|---:|
| bulk | 1 | 1587 | 7.15 | 378 | 32.9 (28.3–55.1) | 0.029 | 110 |
| scalar | 1 | 1418 | 5.49 | 365 | 37.3 (31.0–52.4) | 0.0255 | 64 |
| bulk | 6 | 1585 | 6.45 | 375 | 28.0 (26.4–49.6) | 0.204 | 107 |
| scalar | 6 | 1475 | 4.97 | 368 | 92.4 (85.2–113.5) | 0.0619 | 344 |
| bulk | 256 | 1838 | 6.77 | 395 | 32.8 (29.2–38.8) | 7.45 | 107 |
| scalar | 256 | 1737 | 5.41 | 441 | 2,929.6 (2,887.1–3,014.1) | 0.0833 | 16,486 |
| bulk | 4,096 | 1886 | 6.62 | 395 | 29.8 (26.8–36.8) | 131 | 123 |
| scalar | 4,096 | 1785 | 5.70 | 542 | 46,445.5 (45,738.6–48,147.2) | 0.0841 | 263,536 |
| byte-loop | 4,096 | 1631 | 7.22 | 442 | 45,107.8 (44,870.5–45,766.0) | 0.0866 | 439,428 |
| bulk | 65,536 | 1941 | 6.27 | 402 | 37.2 (32.3–42.8) | 1,680 | 139 |
| scalar | 65,536 | 1842 | 5.89 | 770 | 735,151.3 (730,972.5–738,753.3) | 0.085 | 4,216,265 |
| bulk | 65,537 | 1953 | 7.67 | 402 | 65.1 (60.9–74.0) | 960 | 198 |
| scalar | 65,537 | 1854 | 7.45 | 781 | 734,273.9 (731,343.5–738,430.4) | 0.0851 | 4,216,333 |
| bulk | 1,048,576 | 2000 | 6.57 | 432 | 596.2 (572.9–605.2) | 1,680 | 980 |
| scalar | 1,048,576 | 1899 | 7.65 | 821 | 11,803,871.1 (11,764,885.8–11,841,034.2) | 0.0847 | 67,459,572 |

Startup and fuel are medians. Throughput uses median execution time.
Only the 1-byte and 6-byte scalar fuel totals are exact. All others are
**lower bounds**. Add the final `LowerBound(n)` to the delta of
`oneshot_settled_units`. An `Exact(n)` is already in the delta.
See [terminal accounting](../../../doc/designs/fuel-scheduling.md#terminal-fuel-and-process-ownership).
Fuel does not measure host work or scale with bytes copied by a single bulk instruction.

- For N bytes, scalar and byte-loop counted N creations, N transfers and
  N completion reads. Bulk counted one creation and one completion read.
  Transfers were 1 through 64 KiB, 2 at 65,537 and 16 at 1 MiB.
- Both tiny fixtures use one page total. For N ≥ 256, the range fixtures
  use `ceil((N + 16) / 65536)` data pages, plus one private adapter page
  for scalar. At 1 MiB that means 17 versus 18 pages. The extra byte-loop
  uses one page. The harness also retains N expected and N captured bytes.
  Page counts describe guest capacity. Per-Cell RSS was not measured.
- [Controls](controls.rs) checked successive two-byte accepts, failure after
  two visible bytes, a caught failure followed by a distinct write, flush
  failure after acceptance, blocked suffix and flush cancellation, and
  ordered calls around an empty range. Cancellation released stdout and
  filesystem ownership. Five invalid ranges trapped without output.
  Synthetic transfer statuses isolated zero progress and completion failure.

## After architectural review

First qualify the v2 builder with unit, byte and alembic fixtures, memory
limit and import diagnostics, invalid ranges, failure and cancellation
controls. Keep v1 as a comparison until the decision lands. Since v1 has
not shipped, migrate the core and command contracts, frontend examples,
copy-byte fixture, negative fixtures and deterministic probe together.
Keep the source byte signature and the public P3 command unchanged.
Reject mixed versions. Retire v1 only under separate approval.

Decide stdin independently before migrating copy-byte. The current builder
rejects `read_byte`, so there is no production buffering to verify yet.
A persistent input stream with retained unread bytes can amortize scalar
reads. A range read needs a count, short-read semantics and distinct EOF
and error results. Test delivery of buffered bytes before sticky EOF or
failure, and early reader cleanup. Output performance alone does not
justify symmetric input signatures.

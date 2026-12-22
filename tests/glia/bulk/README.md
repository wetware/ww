# Glia stdout in Wetware Cells

The [production builder](../../../glia/driver/src/builder.rs) supplies the
[ABI v2 adapter](../../../glia/driver/src/stdout.wat). The
[decision log](../../../doc/glia/decisions.md#bulk-stdout-december-16-2026)
records why the maintainer chose bulk-only stdout for
[#1006](https://github.com/wetware/ww/issues/1006). The
[core ABI](../../../doc/glia/core-abi.md) defines the memory layout and
failure semantics. [#1012](https://github.com/wetware/ww/issues/1012)
owns the [frontend and standard library requirements](../../../doc/glia/frontend-contract.md#stdout-lowering).

## Production replay

From the repository root with the usual Glia P3 prerequisites, run

```sh
make test-glia-stage
cargo test --locked -p ww --test glia_stage -- --ignored --nocapture
```

The first command runs in Fast CI. The second prints the operation counts.
Set `GLIA_BULK_PROBE=1` on the second command for repeated timing samples.
No test sets a performance threshold.

[The harness](mod.rs) sends core WAT through the driver and assembler Cells.
It checks each image against independent encoding of the builder's WAT.
It runs the unmodified command against a concurrently drained 64 KiB pipe
and compares every byte. A separate Cell replay inserts counters into the
generated WAT and traps on a count mismatch at command return. Counters
cover stream creation, opening, transfers, closing, completion reads and
future release. They do not measure system calls. The production builder
has no dependency on the test templates.

Each `case` line gives path, payload bytes, component bytes, stream creations,
transfers and completion reads. Each optional `sample` gives repetition,
compile time, startup time, execution time (all ns), settled one-shot fuel
and terminal disposition. The compile value repeats for one image.
Inspect the generated WAT and Wasm under `target/glia/`.

## Production versus prototype at [8fee2fdf](https://github.com/wetware/ww/tree/8fee2fdf15dd1117dc83deb5d694b0628cfc5d36/tests/glia/bulk)

Sharing the range check with stdin adds 29 bytes to the stdout-only
commands below. The operation counts remain unchanged.

Local macOS ARM64, Rust 1.99.1, Wasmtime 48.0.11 fork `07f22883`.
Production and prototype counts matched for every common row.
Counts below apply to the draining pipe. Short transfers can increase
the transfer count.

| Operation | Prototype Wasm B | Production Wasm B | Streams | Transfers | Completions |
|---|---:|---:|---:|---:|---:|
| Empty range at memory end | — | 1587 | 0 | 0 | 0 |
| FF | 1587 | 1587 | 1 | 1 | 1 |
| ⚗️ | 1585 | 1585 | 1 | 1 | 1 |
| 256 bytes | 1838 | 1838 | 1 | 1 | 1 |
| 4,096 bytes | 1886 | 1886 | 1 | 1 | 1 |
| 4,096 length-one calls | 1631 | 1631 | 4096 | 4096 | 4096 |
| 65,536 bytes | 1941 | 1941 | 1 | 1 | 1 |
| 65,537 bytes | 1953 | 1953 | 1 | 2 | 1 |
| 1 MiB | 2000 | 2000 | 1 | 16 | 1 |

The driver occupied 1,307,006 bytes, the assembler 1,460,607 and the
memory-free unit command 370. The [core tests](../core.rs) check
entry tags, memory declarations and growth, mixed versions, exact output
and empty stderr. [Fault controls](controls.rs) check two-byte sink accepts,
failed or blocked suffixes, completion failure, recovery, cancellation
and invalid ranges. A separate instrumented command limits canonical
writes to two bytes. It must send the six-byte payload in three transfers.
Other injected statuses isolate zero progress, excessive progress and
failure after full transfer.

## Historical scalar baseline

The [investigation](https://github.com/wetware/ww/pull/1009) used the
v1 builder and a separate v2 prototype. To reproduce the scalar and bulk
timings together, use a separate checkout at
[`8bafbdaf`](https://github.com/wetware/ww/tree/8bafbdaf45270976cdd74a2fd4244d26535de633/tests/glia/bulk)
with the same P3 prerequisites. Run these commands in that checkout.

```sh
make glia-stage-fixtures
GLIA_BULK_PROBE=1 cargo test --locked -p ww --test glia_stage -- --ignored --nocapture
```

The following comparison and measurements describe that revision.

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

### Historical measurements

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
- [Controls](https://github.com/wetware/ww/blob/8bafbdaf45270976cdd74a2fd4244d26535de633/tests/glia/bulk/controls.rs) checked successive two-byte accepts, failure after
  two visible bytes, a caught failure followed by a distinct write, flush
  failure after acceptance, blocked suffix and flush cancellation, and
  ordered calls around an empty range. Cancellation released stdout and
  filesystem ownership. Five invalid ranges trapped without output.
  Synthetic transfer statuses isolated zero progress and completion failure.

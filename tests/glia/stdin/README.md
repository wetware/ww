# Stdin experiment in ordinary Wetware Cells

**Proposed for [#1006](https://github.com/wetware/ww/issues/1006) review.**
Add only `"glia.command.v2" "read" (param i32 i32) (result i32)`.
Keep [`IO::read_byte`](../../../doc/glia/command-contract.md#source-operations)
as a source operation. Give the command one buffered reader shared by byte
and range operations. The production builder still rejects stdin.

For a parser consuming a byte at a time, moving the same 4 KiB refill
loop from the adapter into the caller gave overlapping 1 MiB times and
the same median fuel. Direct ranges avoided per-byte calls. A mixed
adapter matched range throughput when reading a header byte and the rest
of each block, but needed another import, reserved storage and a copy.
Revisit mixed if independent frontends cannot share a cursor or a real
parser demonstrates a material cost for caller buffering. A scalar-only
adapter could hide memory from a byte-only app, but still needs canonical
storage and gives a block consumer no direct destination.

## Proposed contract

- Reuse the [v2 provider](../../../doc/glia/core-abi.md#memory-and-suspension)
  for either direction. Keep pure commands memory-free. Preserve the
  memory limits, one active call, and scratch at `[0,16)`. Validate
  unsigned `ptr >= 16` and widened `ptr + len <= memory.size * 65536`
  before any I/O, even at EOF. Trap on invalid ranges. A valid zero
  length returns 0 without opening or advancing anything, even after error.
- Keep the destination exclusively available through suspension. For
  positive lengths offer at most 65,536 bytes once. Wait only for data
  or a terminal condition. Return the first positive count, even if short.
  Only that prefix is initialized. Never loop to fill the request.
- Lazily acquire one P3 reader and completion future per invocation.
  Move the tuple into globals before reusing scratch. Deliver a final
  count before consuming completion. At stream end, successful completion
  means sticky 0 (EOF), failed completion means sticky −1 (`ReadError`).
  Impossible counts, zero progress without end, and unexpected stream
  statuses trap. Cancellation tears down the Cell. Drop both handles
  exactly once. On early return, skip the future read and discard unread
  input. Never turn early return into an implicit drain.
- Lower `IO::read_byte` to a cursor over a bounded refill area. Map a
  positive refill to successive `Some` values including 0 and 255, EOF to
  `None`, and −1 to a catchable failure at the requesting read. No speculative
  refill while bytes remain. The experimental scalar import uses 0–255,
  −1 for EOF and −2 for failure. Those tags stay inside the experiment.

For [#1012](https://github.com/wetware/ww/issues/1012), route **all**
source reads through that cursor. A range first returns up to its requested
length from the unread suffix, without waiting for more. With no suffix
it can read directly. A second private reader or raw call can skip
prefetched bytes. A parser or incremental text decoder must retain
lookahead and incomplete encodings across refills. Keep decoding out of
the adapter. Use a one-byte destination when minimizing guest read-ahead
matters. The host can still read ahead. Unread bytes do not carry over to
another command.

A WasmGC array has no linear pointer. Root the destination across suspension,
read into bounded linear staging, then copy only the confirmed prefix into
the array. Account for staging plus the live array and one extra copy per
byte. A linear consumer can use the destination directly. These are design
costs. The probe uses handwritten linear WAT and measures no GC or frontend.

After approval, scope [#865 checkpoint 3c](https://github.com/wetware/ww/issues/865)
to validating the optional read import and shared memory, generating only
needed adapters, adding cleanup before task return, and moving the copy-byte
and lifecycle checks through the builder. Keep v1 rejected, direct assembly,
stdout and command tags unchanged. Keep [#866](https://github.com/wetware/ww/issues/866)
staged. No contract change here.

## Replay

From the repository root with the usual P3 prerequisites, run

```sh
make glia-stage-fixtures
GLIA_STDIN_PROBE=1 cargo test --locked -p ww --test glia_stage -- --ignored --nocapture
```

[The harness](mod.rs) extends the production stdout and command templates
only in the test. The driver invokes the production assembler Cell in
`assemble` mode. Each result must match independent WAT encoding. The
harness separately authorizes execution. Inspect `target/glia/stdin-*`.
The production builder has no dependency on these fragments.

[Controls](controls.rs) passed locally on `b80f27f2` plus this probe.

- One loaded copy command ran after three separate spawns with 00, FF and
  empty input. Each returned 0 and matched stdout with empty stderr.
  An uncaught injected input error returned the WIT error.
- Each path echoed 1, 3 and 2 bytes in order. The producer waited for each
  echo before sending again and closed only after the last response.
  A separate launcher pump reproduced 262,147 bytes across 64 KiB pipes
  with concurrent input, bulk stdout, stderr drain and wait.
- A host `AsyncRead` supplied 00 FF 2A then EOF or an error. Each path
  checked the bytes before two identical terminal results with no extra
  P3 read. Mixed consumed byte, one-byte range, byte. A separate FF then
  error case checked two caught failures. Six invalid ranges trapped.
  An empty range at memory end opened no stream.
- Early return after FF with two unread bytes and the producer open
  completed without EOF. [Adapter counters](input.wat) check both drops
  and zero completion reads on early return, one on exhaustion. The
  cancellation control emitted a marker only after canonical `BLOCKED`,
  then dropped the pending run. Both controls observed reader closure,
  stdout closure and filesystem cleanup. Cancellation observes Store
  teardown externally, without guest counters after cancellation.

## Measurements

Apple M5 Max, macOS ARM64, Rust 1.99.1, Wasmtime 48.0.11 fork `07f22883`,
unoptimized host tests. One compilation per benchmark image, fresh
ordinary Cells on the same ticked Engine, one-shot fuel budget 1 billion,
10 million per epoch. Discard one warmup, then seven repetitions per
size and echo sequence, in table order. Times show median (min–max).
No timing threshold. The images include counters, checking and stdout.

| Path | Wasm bytes | Compile ms | First byte echo µs | Next 3 bytes µs | Last 2 bytes µs | Sustained MiB/s |
|---|---:|---:|---:|---:|---:|---:|
| Scalar | 2627 | 7.17 | 54.4 (52.0–70.8) | 74.0 (72.1–83.8) | 62.1 (60.3–66.9) | 20.99 |
| Library | 2623 | 7.51 | 54.5 (52.9–66.5) | 73.7 (71.8–81.6) | 62.0 (58.2–66.8) | 21.24 |
| Bulk | 2569 | 7.91 | 55.5 (53.2–81.2) | 52.0 (46.5–60.4) | 50.6 (46.1–54.0) | 31.91 |
| Mixed | 2827 | 8.08 | 54.9 (52.9–74.5) | 75.2 (64.2–93.2) | 59.1 (50.9–72.4) | 31.90 |

Echo times measure producer write through receipt of the complete echo in
separate commands. They include stdout and scheduling. Bulk echoes each
range, the others echo each byte. First-byte latency is an observable
round trip, an upper bound on input latency. Sustained rates estimate
the incremental 960 KiB divided by the difference between median 1 MiB
and 64 KiB execution times. They include byte verification and backpressure.

Each benchmark consumes repeating 00 through FF from a 64 KiB Tokio
duplex pipe. The producer starts at initialization, writes the payload
and shuts down. Startup covers construction through initialization.
Execution covers entry through return, including per-byte checking, EOF,
and one 12-byte stdout record. Exclude teardown and host comparison.
All paths used one stream, one future and one completion. P3 read counts
including EOF were **2, 2, 2, 17, 18, 257** in ascending payload order.
Shorter producer chunks can increase counts. These are not syscall counts.

| Input bytes | Scalar µs | Library µs | Bulk µs | Mixed µs |
|---:|---:|---:|---:|---:|
| 1 | 142.6 (117.0–174.2) | 111.8 (104.2–131.3) | 114.7 (100.2–139.8) | 121.0 (105.1–130.9) |
| 256 | 120.9 (105.6–144.6) | 102.3 (100.6–140.2) | 109.0 (103.3–112.2) | 108.1 (103.0–135.9) |
| 4096 | 263.9 (243.6–275.1) | 262.9 (248.7–279.0) | 195.7 (187.6–202.3) | 198.2 (191.0–210.0) |
| 65536 | 3051 (2907–3096) | 3042 (2995–3114) | 2037 (1970–2049) | 2012 (1936–2053) |
| 65537 | 2996 (2916–3111) | 3045 (2891–3082) | 2071 (1994–2972) | 2091 (2030–2107) |
| 1048576 | 47717 (46933–48328) | 47183 (45538–49494) | 31418 (30687–31883) | 31402 (30502–31984) |

Median startup ranged from 378 to 460 µs across cases. Fuel below uses
the settled one-shot delta with `Exact` terminal disposition. For a replay
with `LowerBound(n)`, add n to the delta and report a lower bound per
[terminal accounting](../../../doc/designs/fuel-scheduling.md#terminal-fuel-and-process-ownership).

| Input bytes | Scalar and Library | Bulk | Mixed |
|---:|---:|---:|---:|
| 1 | 420 | 397 | 438 |
| 256 | 7305 | 4987 | 5067 |
| 4096 | 110972 | 74094 | 74174 |
| 65536 | 1771082 | 1181244 | 1182314 |
| 65537 | 1771204 | 1181357 | 1182454 |
| 1048576 | 28332842 | 18895644 | 18912554 |

All images use one 64 KiB page. Scalar and Library put the same
[4 KiB cursor](byte.wat) in adapter and caller respectively. Bulk uses
one 4 KiB destination. [Mixed](mixed.wat) reserves both buffers and
alternates one byte with a range. A full refill copies the remaining
4,095 bytes. The host also buffers independently in
`AsyncStdinStream` and `AsyncReadStream` (64 KiB allocations, channel
capacity one, plus in-flight and retained data). No peak RSS measurement.

Output records give `image,path,bytes,compile_ns`,
`echo,path,rep,burst_bytes,elapsed_ns` and
`stdin,path,bytes,rep,reads,startup_ns,execution_ns,settled,terminal`.

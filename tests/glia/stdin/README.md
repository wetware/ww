# ABI v2 stdin in Wetware Cells

The [builder](../../../glia/driver/src/builder.rs) supplies one
[bulk reader](../../../glia/driver/src/stdin.wat) for the command.
The [caller](caller.wat.in) shares one 4 KiB refill area between byte
and range reads. The [decision log](../../../doc/glia/decisions.md#bulk-stdin-december-16-2026)
explains the split. See the [core ABI](../../../doc/glia/core-abi.md#stdin)
and [frontend obligations](../../../doc/glia/frontend-contract.md#stdin-lowering).
These handwritten fixtures do not qualify the frontend or standard library.

## Production replay

Run from the repository root with the usual P3 prerequisites.

```sh
make test-glia-stage
cargo test --locked -p ww --test glia_stage -- --ignored --nocapture
wc -c target/glia/{driver,assembler,unit,alembic,copy-byte,stdin-pump}.wasm
wasm-tools component wit target/glia/copy-byte.wasm
```

Fast CI runs the first command. The second prints counts and sizes.
Set `GLIA_STDIN_PROBE=1` on the second command for seven timed repetitions
after warmup. No test sets a latency threshold. The timed commands check
every byte and return the total as four little-endian bytes on stdout.

[Controls](controls.rs) use the driver and assembler Cells. Only the harness
can load the result. The ordinary suite checks the following outcomes.

- One loaded [copy command](../abi/copy-byte.wat) received `00`, `ff` or
  empty input after spawn. Each run reproduced the input with status 0
  and empty stderr. An uncaught input error returned the WIT error.
- The producer waited for each echo before sending the next burst of
  1, 3 and 2 bytes. The first byte arrived while the producer was open.
  A concurrent launcher pump reproduced 262,147 bytes over 64 KiB pipes.
- A host reader supplied `00 ff 2a 80` then EOF or an error. The caller
  consumed byte, range, byte, range before observing the sticky result.
  The raw reader left the suffix beyond the confirmed count untouched.
  A separate replay combined the final count and stream end in one status.
- Empty requests opened no stream and consumed no input. Invalid ranges
  trapped, including empty requests after EOF and failure.
- Early return dropped both handles without reading the completion future.
  The cancellation replay emitted a marker only after a blocked canonical
  read. Dropping the pending run tore down the Cell. Both cases checked
  reader closure, stdout closure and completed filesystem cleanup. Guest
  counters cannot run after cancellation.

[Separate replays](mod.rs) insert counters into the generated WAT before
assembly. They check stream opens, canonical reads, completion reads and
both handle drops. With a 64 KiB pipe and 4 KiB requests, both a byte loop
over the caller buffer and direct ranges consumed 1 MiB using one stream,
257 reads including EOF, one completion and one drop per handle. Shorter
producer bursts can increase the read count.

Local macOS ARM64 sizes with Rust 1.99.1, in bytes against the independent
8,388,608-byte admission limit per Cell, exclude test instrumentation.

| Driver | Assembler | Unit | Alembic | Copy byte | Pump |
|---:|---:|---:|---:|---:|---:|
| 1,311,009 | 1,460,607 | 370 | 1,614 | 2,240 | 2,265 |

The copy command has 187 core bytes plus 2,053 bytes of component framing,
adapter and wiring. For the separate deterministic tag and link probe run
`python3 tests/glia/abi/probe.py .context/tmp/glia-abi` with wasm-tools
1.258.0 and Wasmtime 47.0.3 on PATH.

## Historical investigation

The tables below describe the four experimental paths at
[8fee2fdf](https://github.com/wetware/ww/tree/8fee2fdf15dd1117dc83deb5d694b0628cfc5d36/tests/glia/stdin).
Use the [original replay instructions](https://github.com/wetware/ww/blob/8fee2fdf15dd1117dc83deb5d694b0628cfc5d36/tests/glia/stdin/README.md#replay)
at that revision for the scalar and mixed adapters. Current benchmarks
use the production ABI only.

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
one 4 KiB destination. [Mixed](https://github.com/wetware/ww/blob/8fee2fdf15dd1117dc83deb5d694b0628cfc5d36/tests/glia/stdin/mixed.wat) reserves both buffers and
alternates one byte with a range. A full refill copies the remaining
4,095 bytes. The host also buffers independently in
`AsyncStdinStream` and `AsyncReadStream` (64 KiB allocations, channel
capacity one, plus in-flight and retained data). No peak RSS measurement.

Output records give `image,path,bytes,compile_ns`,
`echo,path,rep,burst_bytes,elapsed_ns` and
`stdin,path,bytes,rep,reads,startup_ns,execution_ns,settled,terminal`.

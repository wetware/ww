# Core command ABI v2

The [builder](../../glia/driver/src/builder.rs) accepts one core module.
The [frontend](frontend-contract.md) must retain source types, failure
alternatives and spans in checked IR. The core boundary carries byte ranges
and completion tags.

| Core item | Signature | Meaning |
|---|---|---|
| Required function export `glia_main_v2` | `() -> i32` | Invoke source `main ()` once. Return 0 for normal unit completion and 1 for an uncaught typed failure. |
| Stdin function import `"glia.command.v2" "read"` | `(i32, i32) -> i32` | Read up to `len` bytes at `ptr`. Return a positive count, 0 for clean EOF or an empty request, or −1 for `ReadError`. |
| Stdout function import `"glia.command.v2" "write"` | `(i32, i32) -> i32` | Write `len` bytes at `ptr`. Return 0 for success or 1 for `WriteError`. |
| I/O memory import `"glia.data.v2" "memory"` | Unshared memory32 | One private memory for application data and adapter scratch space. |

Each function import is optional and may appear at most once. Import memory
exactly once for either or both functions. Omit the memory import otherwise.
An import-free command needs no memory
or I/O adapter. The application can define its own memory in that case.
The builder rejects other imports, mixed ABI versions and core start sections.
A start function could perform work before command invocation.
Other exports stay private to the component. The entry name identifies the
version even for a pure command. The [core emitter](core-emission.md) currently
supports scalar commands and byte output. For an incompatible interface, diagnose the
ABI version, offending item and expected signature where applicable.

## Memory and suspension

The builder instantiates a private memory provider for each command with I/O.
The application and adapter import the same memory. Canonical operations
use that memory too. An application with I/O must declare no other memory.
Use standard 65,536-byte pages and a minimum of at least one
page. The provider preserves the declared minimum and optional maximum.
The component exposes no memory to its caller.

The adapter reserves `[0, 16)` for input handles, completion and wait records.
The application owns all other bytes. Both functions treat `ptr` and `len` as
unsigned i32 values. Require `ptr >= 16` and
`u64(ptr) + u64(len) <= (u64(memory.size) << 16)`. Widen before addition
and page conversion. Invalid ranges trap before I/O, even for zero length
or after a terminal input result. A valid empty request returns 0 without
opening or advancing a stream. An empty read reveals no terminal condition.

The adapter assumes one active call. Across suspension the application
must reserve the read destination exclusively and keep write bytes unchanged
until the respective call returns. WasmGC arrays require linear staging.
See [stdin lowering](frontend-contract.md#stdin-lowering) for input.
For output, keep the source rooted while copying into bounded application
storage. If a value needs multiple ranges, specify the observable calls
and failure points before promising single-call semantics.

## Stdin

For a valid nonempty `read(ptr, len)`, the adapter follows these rules.

1. On the first call, acquire one P3 reader and one completion future from
   `read-via-stream`. Move both handles out of scratch into private globals.
   Reuse the pair across reads in this invocation, including intervening writes.
2. While the stream is active, offer `min(len, 65536)` bytes once. Wait for
   data or stream end. Return the first positive count `n` immediately,
   even when the stream ends with that transfer. Initialize only
   `[ptr, ptr + n)`. Never loop to fill the request. An excessive count,
   zero progress without stream end or an unexpected transfer status traps.
3. After stream end, check the completion future on the first read that
   has no bytes to return. Return 0 for successful completion or −1 for
   failed completion. Drop both handles once. Return the same result on
   every later valid nonempty read without further I/O.
4. If the core entry returns with both handles still live, drop the
   reader and future before command completion. Discard unread input without
   waiting for EOF or reading the future. On traps or cancellation the Cell
   tears down outstanding resources.

The adapter maintains stream state. The [source reader](command-contract.md#shared-input-reader)
owns any bytes it prefetched. The core ABI has no `read_byte` import.

## Stdout

1. Open one P3 `write-via-stream` stream with one completion future per
   nonempty call. Send at most 65,536 bytes per transfer directly from
   application memory. Advance only by a confirmed positive count no greater
   than the offered chunk. On a short transfer, send only the remaining
   suffix. Stop on zero progress, an excessive count or transfer failure.
2. Close the writer even on transfer failure. Await and release the completion
   future. Return 0 only after full transfer and successful host completion.
   Otherwise return 1 to the originating call. A prefix or the entire payload
   may already be visible. Never retry a failed write implicitly.
   Cancellation tears down the Cell and releases outstanding handles.

The caller supplies the encoding. Each `IO::write_byte` lowers to one
length-one call. Preserve order and separate failure points even for
adjacent writes. See [stdout lowering](frontend-contract.md#stdout-lowering).

## Command adapter

Complete component WAT bypasses the builder. The assembler validates both
paths against the selected Engine features, command export and
[allowed imports](../../glia/assembler/src/profile.wat). The builder generates
one I/O adapter with `wasi:cli/types@0.3.0` for either direction. Only
`read` requires `wasi:cli/stdin@0.3.0`. Only `write` requires
`wasi:cli/stdout@0.3.0`.
A private core import adds no external execution grant.

Export instance `wasi:cli/run@0.3.0` with `run: async func() -> result`.
Run the core entry once per invocation. Use `canon task.return (result (result))`
with tag 0 for `ok(())` or 1 for `err(())`. Other tags trap.
A normal unit return emits no bytes of its own. Source `attempt` can recover
a typed failure. Only an uncaught failure maps to the WIT error. ABI faults,
traps and cancellation bypass typed recovery.

WIT supplies no numeric exit-code payload. The harness expects exit 0 for
success and nonzero for failure. See [Wetware’s guest interface](../api/wasm-guest.md)
and the [pinned command WIT](../../std/system/wit/deps/cli.wit).

## Command examples

[unit.wat](../../tests/glia/abi/unit.wat) returns unit without I/O.
[alembic.wat](../../tests/glia/abi/alembic.wat) emits ⚗️
(`E2 9A 97 EF B8 8F`) in one six-byte write without a newline.

Run `make test-glia-stage` with the repository's WASI P3 build prerequisites.
For these two examples the harness saves the core input, generated component WAT,
assembled command and captured stdout under `target/glia/`. It checks that
encoding the captured WAT reproduces the assembled bytes, then runs the
command under a separate grant.

```sh
cat target/glia/alembic.core.wat target/glia/alembic.wat
wasm-tools component wit target/glia/alembic.wasm
od -An -tx1 target/glia/alembic.stdout
```

The same suite runs [copy-byte.wat](../../tests/glia/abi/copy-byte.wat)
with both `read` and `write`. The command copies one byte, returns unit at EOF and
propagates a read or write failure. The [stdin controls](../../tests/glia/stdin/controls.rs)
exercise post-spawn input and caller buffering in handwritten core WAT.
The [historical v1 probe and replay instructions](https://github.com/wetware/ww/blob/8fee2fdf15dd1117dc83deb5d694b0628cfc5d36/doc/glia/core-abi.md#historical-input-fixture)
apply to that earlier revision.

### Emit a computed result from another frontend

Use [multiply.wat](../../tests/glia/abi/multiply.wat) as a complete core
module example. It reproduces the [handwritten arithmetic control](evidence/README.md)
with explicit output. Emit the two imports, then export `glia_main_v2`.
The command multiplies 6 by 7 and encodes the two-digit product in ASCII.
It divides by 10 for the tens digit and takes the remainder for the units
digit. Adding `0x30` converts each digit to a byte.

The command stores the digits at offsets 16 and 17 and calls `write(16, 2)`
once. Returning the write result propagates an uncaught `WriteError` as
command failure. This example assumes a product from 10 through 99.

The [Cell suite](../../tests/glia/core.rs) changes only the second operand
from 7 to 8. The driver wraps each source and runs the assembler Cell.
The harness checks the component against the captured WAT, then loads
and spawns each command with separate execution authority. Both runs
require empty stderr and exit 0. A separate Cell replay checks one host
write and one flush per result.

| Operands | Exact stdout | Core bytes | Framing, adapter and wiring | Component bytes |
|---|---|---:|---:|---:|
| 6 × 7 | `42` (hex `34 32`) | 171 | 1,479 | 1,650 |
| 6 × 8 | `48` (hex `34 38`) | 171 | 1,479 | 1,650 |

The harness independently encodes the core and compares it with module 0
of the assembled component. Subtract the encoded core size from the final
component size to measure overhead. Replay from the repository root.

```sh
make test-glia-stage
for name in multiply multiply-edited; do
  base=target/glia/$name
  cat "$base.core.wat" "$base.wat"
  wc -c "$base.core.wasm" "$base.wasm" "$base.stderr"
  od -An -tx1 "$base.stdout"
  test "$(cat "$base.exit")" = 0 || exit 1
done
cat target/glia/malformed-core.stderr target/glia/malformed.stderr
```

The [archived malformed input](evidence/source/malformed.wat) exercises
the builder. Its diagnostic points to `bogus` at line 1, column 15.
The [direct assembly cases](../../tests/glia_stage.rs) separately pass
an incomplete component to the assembler. Both failures must produce
a stage diagnostic and zero artifact bytes.

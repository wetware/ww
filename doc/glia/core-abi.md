# Core command ABI v2

The [builder](../../glia/driver/src/builder.rs) accepts one core module.
The [frontend](frontend-contract.md) must retain source types, failure
alternatives and spans in checked IR. The core boundary carries byte ranges
and completion tags.

| Core item | Signature | Meaning |
|---|---|---|
| Required function export `glia_main_v2` | `() -> i32` | Invoke source `main ()` once. Return 0 for normal unit completion and 1 for an uncaught typed failure. |
| Stdout function import `"glia.command.v2" "write"` | `(i32, i32) -> i32` | Write `len` bytes at `ptr`. Return 0 for success or 1 for `WriteError`. |
| Stdout memory import `"glia.data.v2" "memory"` | Unshared memory32 | One private memory for application data and adapter scratch space. |

Import each stdout item once or omit both. An import-free command needs no memory
or stdout adapter. The application can define its own memory in that case.
The builder rejects other imports, mixed ABI versions and core start sections.
A start function could perform work before command invocation.
Other exports stay private to the component. The entry name identifies the
version even for a pure command. For an incompatible interface, diagnose the
ABI version, offending item and expected signature where applicable.

## Memory and suspension

The builder instantiates a private memory provider for each stdout command.
The application and adapter import the same memory. Canonical operations
use that memory too. The application must declare one memory import and no
other memory. Use standard 65,536-byte pages and a minimum of at least one
page. The provider preserves the declared minimum and optional maximum.
The component exposes no memory to its caller.

The adapter reserves `[0, 16)` for completion and wait records. The application
owns all other bytes. This layout is a convention within one command.
The application must keep the requested bytes available and unchanged
until `write` returns, including across suspension. The adapter assumes one
active caller. Reentry would require separate scratch space and independent
payload lifetimes for concurrent calls.

WasmGC arrays have no linear address. A future frontend must keep the source
rooted while copying into bounded application storage. Keep the staged bytes
live across suspension. If a value needs multiple ranges, specify the
observable calls and failure points before promising single-call semantics.

## Stdout

1. Treat `ptr` and `len` as unsigned i32 values. Require `ptr >= 16` and
   `u64(ptr) + u64(len) <= (u64(memory.size) << 16)`. Widen before both
   calculations. An invalid range traps before output, even for zero length.
   A valid empty range returns 0 without opening a stream.
2. Open one P3 `write-via-stream` stream with one completion future per
   nonempty call. Send at most 65,536 bytes per transfer directly from
   application memory. Advance only by a confirmed positive count no greater
   than the offered chunk. On a short transfer, send only the remaining
   suffix. Stop on zero progress, an excessive count or transfer failure.
3. Close the writer even on transfer failure. Await and release the completion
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
[allowed imports](../../glia/assembler/src/profile.wat). The stdout adapter
uses `wasi:cli/types@0.3.0` and `wasi:cli/stdout@0.3.0`.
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
For each example the harness saves the core input, generated component WAT,
assembled command and captured stdout under `target/glia/`. It checks that
encoding the captured WAT reproduces the assembled bytes, then runs the
command under a separate grant.

```sh
cat target/glia/alembic.core.wat target/glia/alembic.wat
wasm-tools component wit target/glia/alembic.wasm
od -An -tx1 target/glia/alembic.stdout
```

## Historical input fixture

[copy-byte.wat](../../tests/glia/abi/copy-byte.wat) remains v1-only.
The v2 builder rejects it. The fixture copies one byte, returns unit at EOF
and propagates a read or write failure. Its deterministic probe uses
`glia_main_v1` and the old `read_byte` and `write_byte` imports.
The probe runs five v1 cases. It checks v2 linking for unit, alembic and
four negative fixtures without executing v2 commands. Run with Python 3,
wasm-tools 1.258.0 and Wasmtime 47.0.3 on PATH.

```sh
python3 tests/glia/abi/probe.py .context/tmp/glia-abi
```

Checkpoint 3c of [#865](https://github.com/wetware/ww/issues/865) must evaluate
the input ABI independently and migrate the fixture. Evaluate the
[v1 plan](https://github.com/wetware/ww/blob/6a060a90fc2b36fc6670aff9fe3fd3fa86d63af0/doc/glia/core-abi.md#command-adapter)
for one persistent input stream, retention of unread bytes and early
release of the reader and future without waiting for EOF. The
[source read semantics](command-contract.md#source-operations) still apply.

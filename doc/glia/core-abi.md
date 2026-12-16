# Core command ABI v1

The #866 frontend emits one core module against this #865 builder interface.
The maintainer ratified these names, signatures and scalar tags for the first command profile. The encoded boundary carries bytes and command
completion. The checked IR retains source types, failure alternatives and spans.

| Core item | Signature | Meaning |
|---|---|---|
| Required function export `glia_main_v1` | `() -> i32` | Invoke source `main ()` once. Return 0 for normal unit completion and 1 for an uncaught typed failure. |
| Optional function import `"glia.command.v1" "read_byte"` | `() -> i32` | Read the next input byte (0–255). −1 denotes clean EOF. −2 denotes `ReadError`. |
| Optional function import `"glia.command.v1" "write_byte"` | `(i32) -> i32` | Accept one byte (0–255). Return 0 only after successful byte transfer and successful host completion. Return 1 for `WriteError`. |

A module that only returns unit needs no imports. The entry export identifies
the ABI even in that case. The builder ignores other core exports. They stay
private to the component. The v1 profile accepts only the listed core imports and requires
the entry signature above. A core start section is outside this profile because
it can perform work at instantiation. The builder must check for a start section
explicitly. Generic Wasm validation accepts valid start sections. Invalid
scalar tags or byte arguments
are ABI faults. No integer is implicitly formatted or used as a user exit code.

## Command adapter

The builder links a compatible core module to private adapters. A component WAT
input goes directly to assembly. Both paths require validation of the final
bytes with the selected Engine features, the command export and allowed imports.
For this source profile the external import allowlist consists of the matching
`wasi:cli/types@0.3.0`, `wasi:cli/stdin@0.3.0` and `wasi:cli/stdout@0.3.0`
interfaces as needed. A private core import adds no external execution grant.

- Export instance `wasi:cli/run@0.3.0` with `run: async func() -> result`.
  Run the core entry once per invocation. Complete the task with `ok(())` or
  `err(())` for tags 0 or 1 respectively. The canonical lowering uses
  `canon task.return (result (result))` with that discriminant. Unit success
  emits zero bytes of its own. A trap or cancellation follows the driver’s
  runtime failure path. Neither creates a catchable source exception.
- Bind `read_byte` to one per-command `read-via-stream` stream and completion
  future. A read may suspend awaiting input supplied after spawn. Preserve
  buffered bytes between calls. After draining the stream, await completion.
  Remember clean EOF or the read failure for subsequent reads. If the command
  finishes early, drop its reader and future without waiting for input EOF.
- Bind `write_byte` to ordered binary stdout. Check the transfer and
  `write-via-stream` completion before reporting success. For example, close
  a one-byte producer after transfer and await the sink result. Transfer or
  completion errors map to `WriteError`. A failed write can follow a partial
  external observation. Never retry it implicitly. Release owned handles on
  completion or cancellation.

The source `attempt` can recover a typed failure before command completion.
Only the uncaught case maps to the WIT error. WIT supplies no numeric exit-code
payload. The command harness expects exit 0 for success and nonzero for failure.
See [Wetware’s guest interface](../api/wasm-guest.md) and the [pinned command WIT](../../std/system/wit/deps/cli.wit).

## Command examples

A frontend can emit [unit.wat](../../tests/glia/abi/unit.wat) to return unit
without I/O. [alembic.wat](../../tests/glia/abi/alembic.wat) calls `write_byte`
six times to emit ⚗️ (`E2 9A 97 EF B8 8F`) without a newline. The core supplies
the encoding. The driver adds the private stdout adapter only for modules that
import `write_byte`. The driver still rejects `read_byte`. Complete component
WAT goes directly to the assembler.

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

## Handwritten fixture and replay

[copy-byte.wat](../../tests/glia/abi/copy-byte.wat) copies a single input byte,
returns unit on EOF and propagates an I/O failure. Another frontend can emit
the same two imports and entry export. Run from the repository root with
Python 3, wasm-tools 1.258.0 and Wasmtime 48.0.1 on PATH.

```sh
python3 tests/glia/abi/probe.py .context/glia-v1
```

The probe assembles the checked-in core examples inside a handwritten test
component by substituting the five known fixture texts. This probe accepts
only those fixture files. Deterministic adapters supply input or failure, verify the output
byte and count writes. Wasmtime enters the async P3 export on the five valid
components. Four otherwise valid cores fail component validation for a missing
entry, an unknown import or the wrong signature on either side. Each diagnostic
names the offending item. The driver must report the ABI version, item
and expected signature when applicable.

This probe covers fixture linking and command status. It does not exercise
the frontend or real P3 streams.

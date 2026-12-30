# First command contract for #865 and #866

The first command profile uses explicit binary I/O. [Core ABI v2](core-abi.md) covers command completion, stdin and stdout. Returning unit from `main ()` succeeds without implicit output. The [frontend contract](frontend-contract.md) covers grammar, evaluation order and phrase checking.

## Source operations

| Declared operation | Success | Effects and failure |
|---|---|---|
| `IO::read_byte : unit → Option Byte` | `Some b` consumes the next octet, including 0 or 255. `None` means clean EOF and stays EOF on later reads. | Input, possible suspension, typed `ReadError`. Wait when the producer can still send data. |
| `IO::write_byte : Byte → unit` | Write one octet to stdout, in program order. No encoding, delimiter or newline. | Output, possible suspension, typed `WriteError`. Return unit only after transfer and host completion both succeed. |

`Byte` ranges from 0 to 255. The first command prelude supplies pure `Byte::of_i32 : i32 → Option Byte` (out of range gives `None`) and `Byte::to_i32 : Byte → i32`. The ordinary function `Option::fold fallback f value` returns the supplied fallback for `None` and calls `f b` once for `Some b`. Its callback's latent effects propagate. These predeclared types and functions let a first command consume binary input without requiring general pattern matching.

The following source example specifies the input acceptance test. The [handwritten v2 fixture](../../tests/glia/abi/copy-byte.wat) exercises the command boundary. The command copies at most one byte. Invoke the same component twice, first with a zero byte and then with byte 255, each supplied **after** its spawn returns. Expect hex `00` and `ff`, respectively, and status 0. A third spawn with closed, empty stdin produces empty stdout and status 0.

```ocaml
let main () =
  Option::fold () (func b -> perform IO::write_byte b) (perform IO::read_byte ())
```

Deliver received bytes before reporting the terminal input condition. Return EOF only after the stream ends and the completion result succeeds. A terminal input error yields `ReadError` on the next read after buffered bytes, and on subsequent reads. Preserve the input or output effect when `attempt` catches its typed failure. The [stdout declaration](../../std/system/wit/deps/cli.wit) and [stdin declaration](../../std/kernel/wit/deps/cli.wit) give the P3 types.

For an error oracle, inject a stream that delivers one byte then closes with an error. Two reads must yield the byte and then a typed failure. Inject a failed stdout completion and require `WriteError` at the write. When the failure escapes `main ()`, require P3 `err` and an unsuccessful process status. `main ()` must type-check with a unit result. Neither returning unit nor propagating a failure serializes a source value to stdout. Traps, cancellation and lost transport follow their own driver error paths. A numeric process status alone cannot identify a typed source failure.

Keep `IO::read_digit` and `IO::write_i32` as declared operations of the existing digit fixtures. Their valid-digit inputs and ASCII formatting stay as specified in the corpus. Their deterministic fixture signatures stay specific to that prelude. A library wrapper over raw I/O must expose its residual effects, including unhandled typed failures.

## Shared input reader

Each command invocation has one logical buffered reader for all source
byte and range operations. The caller owns the buffer and cursor. A byte
read consumes one buffered octet. When buffered bytes remain, a nonempty
range read returns as much of the unread suffix as fits. Neither operation
requests more input while bytes remain. An empty range consumes nothing.

In the [handwritten caller](../../tests/glia/stdin/caller.wat.in), the first
byte read refills with `00 ff 2a 80` and consumes `00`. A one-byte range
consumes `ff`, then another byte read consumes `2a`. An eight-byte range
must return the remaining `80` immediately.
Calling [raw `read`](core-abi.md#stdin) directly would skip those bytes
and could block while the producer remains open. Only the next nonempty
read can observe EOF or `ReadError`. Unread input expires with the command.
See [stdin lowering](frontend-contract.md#stdin-lowering) for #1012 and #866.

## Contiguous output

The standard library and frontend must provide explicit contiguous writes.
[Issue #1012](https://github.com/wetware/ww/issues/1012) tracks the API and
[lowering requirements](frontend-contract.md#stdout-lowering). Preserve
`IO::write_byte` as a separate source operation. Each invocation writes a
length-one range. Never coalesce independent calls.

The caller supplies bytes in the required encoding. A valid empty range
succeeds without opening a stream. Each nonempty range uses one stream and
one completion, even across multiple transfers. Return unit only after all
bytes transfer and the host reports success. Report `WriteError` at the
originating call on transfer or completion failure. Some or all bytes may
already be visible. Never retry a failed write implicitly.

## Stage interfaces and ownership

| Owner | Input | Successful output | Rejection boundary |
|---|---|---|---|
| #866 frontend Cell | ML source bytes and the selected prelude | Checked IR lowered to core module WAT for the shared ABI | Source span and diagnostic on stderr. No executable output. |
| #865 shared builder (may reside in the driver) | Core module WAT | Complete native P3 command component WAT | Diagnose unsupported ABI version, import, export or signature before assembly. |
| #865 assembler Cell | Complete component WAT | Encoded component, validated for the selected Engine and command profile | Diagnose malformed WAT, incompatible command export or disallowed import. Complete component input bypasses the builder but takes the same validation path. |
| #865 driver, consumed by #868 | Source or WAT stream and explicitly delegated tools | Validated binary on stdout or successful replacement of the requested file by the CLI | Identify failed stage, relay bounded diagnostics separately, discard incomplete artifact. |

The driver retains an owning `Process` per admitted child until completion or cancellation. Open piped stderr, pump stdin, drain stdout and stderr, and observe `wait` concurrently. Bound each stage's bytes and buffered chunks. Keep draining or cancel when diagnostics exceed the retained limit. Stage final bytes within the existing 8 MiB component limit and check final validation and every stage status before writing binary stdout. For file output, replace the destination only after successful staging. A caller's output-device failure can still interrupt the final copy.

On cancellation, stop new spawns, close streams and request termination
of owned children. A dispatched `wait` can observe cleanup across final
owner release. Explicit `kill` requires a grant for that method. Report
failed cleanup observation separately from confirmed termination.

## Installed execution grants

The [development policy](../../src/cli/glia_cmd/compile/policy.rs) binds
the approved kernel, policy, tools, standard-library directory and optional
shell to one verified effective FHS generation before authorization. A
signed lower layer cannot authorize an overlay replacement. Rebuild the
execution-aware components as [one generation](../capabilities.md#execution-generation).

After owner verification, the [binding](../../src/cli/glia_cmd/compile.rs)
stages direct Executors from the verified tool bytes without provider reads
or compilation during login. Each request caps lifetime fuel at 10,000,000,000
units per Cell, subject to tighter Host ceilings. The session exposes no
general Runtime. Generation retirement blocks further use.

- Source mode grants the driver restricted frontend and assembler stages.
  WAT mode uses the driver and assembler only. The driver wrapper requires
  exact mode arguments and supplies its own child Membrane.
- The shell requires separate approval. Its wrapper rejects caller-supplied
  arguments, environment and Membrane. Both wrappers require piped stderr.
- A fixed command requires independent approval for one canonical executable
  CID. The issuer binds that identity and defers retrieval until use.

### Accepted program

Compilation alone grants no permission to execute the result. The separately
authorized [generated command](../../src/cli/glia_cmd/compile/program.rs)
holds a private, fuel-limited Runtime for inline Wasm only. Before a receipt
accepts the verified output, the command refuses inspection and spawn.
All aliases share one claim. The first valid spawn consumes the claim
**before load**. Failure, cancellation or reply loss after the claim cannot
restore permission. `Executor.withLimits(singleUse = true)` consumes at
dispatch and cannot replace this earlier check. The wrapper verifies the
loaded identity and supplies the policy's child Membrane.

#912 can measure frontend, core, adapter/wiring and final component sizes independently. A bundled component is the first target. Optimizer, shared runtime and cache choices need their own measurements.

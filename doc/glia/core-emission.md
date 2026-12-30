# Glia command emission

The [frontend](../../glia/frontend/src/ir/command.rs) exposes
`glia_frontend::command::core_wat`. Give it a committed command
`&Analysis`, the remaining `&mut u32` work allowance, `SpecializationLimits`
and emission `Limits`. Success returns one owned `String` containing
[ABI v2](core-abi.md) core WAT. The text can outlive the source and analysis.
The checked IR and specialization plan borrow command data and stay private.

## What executes

The emitter walks the shared [typed plan](../../glia/frontend/src/ir/specialize.rs)
and type table from the [value model](../../glia/frontend/src/ir/value.rs)
without revisiting syntax or inferring types. It emits one private function
per reachable specialization in queued discovery order. A call uses its
planned numeric target. Two calls to the same identity function execute
twice, even if both arguments are 10; a named function or callback target
specialized at the same concrete representations shares its body across call
sites.

The sole export, `glia_main_v2`, evaluates the ordered initializer prefix
on each invocation. It includes unused bindings, discards and definitions
after `main`. Successful initialization calls the selected entry once.
Success returns zero. Pure scalar commands that do not observe strings remain
import-free with no memory. No command has a start section. One emitter
handles scalar, byte, string and managed representations through typed
actions; there is no whole-program backend selection.

An i32 argument occupies local zero. Each named i32 binding has its own
local. A discard consumes an i32 with `drop`. Unit has a logical value and no
machine payload. Erasing unit preserves the call that produced it. Static
aliases and function declarations require no runtime storage. Ground managed
values use nullable WasmGC references; strings remain two i32 range operands
and byte/optional byte values remain unboxed i32s with the private `None`
sentinel 256.

## Recursive functions

The planner reserves a body before planning its calls. A recursive edge
reuses that body when the declaration, defining context, concrete argument
and result representations and static callback targets agree. The planner
can pass a statically resolved callback to a recursive function. Ordinary
named functions, including imported wrappers, can also receive closed
named callbacks and forward their exact targets through recursive calls.
A nonrecursive wrapper can ignore a named callback whose parameter remains
unconstrained. The planner checks for references in the defining body,
including nested functions. An unused argument alone does not require the
callback body or its I/O imports.
A callback's own effects occur when it runs. Computed closures and
polymorphic recursion remain outside this profile.

A private call in result position emits `return_call` when the result
representation matches. Result position extends through grouping, the
body of a local binding, selected branches and the final pipeline stage.
The callee leaves the failure flag set for the nearest remaining caller or
command wrapper. Calls with pending work use `call`. For example,
`n + sum (n - 1)` keeps the addition pending and consumes a Wasm frame.
Deep ordinary recursion can exhaust the Wasm stack. Tail calls still
consume fuel and can allocate managed values.

## Byte output

The typed [emitter](../../glia/frontend/src/ir/command_emit.rs) uses one i32
for a byte or an optional byte. An unsigned comparison against 256 accepts
exactly 0 through 255. All other i32 inputs select the private `None` value
256. Each `Option::fold` callback is a shared private body, so a present
option enters one call region and a `None` option passes its fallback. Both
paths yield the result representation. Conversion and folding alone need no
imports.

A planned byte write adds function import zero, `glia.command.v2.write`, and
one page of imported `glia.data.v2.memory`. Internal calls account for the
extra function. Each operation stores its byte at offset 16 and calls
`write(16, 1)` once. The [adapter](core-abi.md#memory-and-suspension) owns
bytes 0 through 15. It completes the transfer and checks the future before the
application can reuse byte 16. A failure sets the shared failure flag and
returns tag 1 from the initializer wrapper or the writing activation; callers
check the flag and return their representation's default. Even failure on the
last completion can leave all bytes visible. No subsequent operation runs
after failure.

## String literal output

```glia
let main () = perform IO::write_string "Hello, World!\n"
```

The syntax arena owns decoded UTF-8. The IR borrows the literal and
records the selected declaration, original argument, operation judgment
and effect occurrence. The planner evaluates groups, local bindings
and references in order. String values can flow through direct aliases
in the same activation and callback scope.

The shared planner specializes named, local and callback function bodies by
origin, concrete parameter/result representations and lexical parent. An
alias of `id` shares its string body with `id`; each call retains its own
instance, argument evaluation and result. Different ground signatures for
the same declaration receive separate bodies; hidden capture parameters
propagate transitively to callers. Body, pending, call, operation and storage
limits apply to planning and are retried deterministically.

Strings stay unboxed in commands. A string argument or result passes through
a private function as two i32 operands: the offset and byte length of an
immutable UTF-8 range in the command data segment. A string argument occupies
two Wasm parameters and a string result returns two i32 values. Local string
bindings store both values in two locals. Calls keep their planned body and
original occurrence identity. The emitter charges both machine operands,
saved operands, local slots, emitted text and literal bytes. Function
captures, string fields in managed products and effectful named helpers are
supported by the same plan; interpolation remains deferred.

Binary values use the same private range layout. The checker keeps
`bytes` distinct from `string`. `String::bytes` reuses both operands.
The two length operations discard the offset. The emitter includes
[range helpers](../../glia/frontend/src/ir/command/ranges.rs) only when
the command uses them. The shared byte lookup checks the index with
unsigned comparison before `i32.load8_u`. The UTF-8 validator checks
remaining length before loading continuation bytes. Scalar counting
uses the existing string invariant and counts non-continuation bytes.

In [the binding example](../../glia/frontend/tests/fixtures/emission/string-bindings.glia),
initializing `path` writes the prefix once. Each use writes the same seven
bytes. An unused initializer still runs. Failure skips later operations.

When a command emits a string literal, the
[emitter](../../glia/frontend/src/ir/command.rs) lays out its bytes once in
action emission order and reserves bytes below 4128 for adapter state, byte
output and the input cursor. It rounds the checked end offset up to 64 KiB
pages. A reference reuses its binding's range without appending another copy.
Two distinct literal occurrences retain their checked source identity even
when their bytes match.

The emitter consumes typed actions without re-inferring types; plan actions
carry checked nodes, layouts and target body indices, so each static binding
and write is validated at planning time. Programs without I/O, range comparison or range helpers
emit neither memory nor a data segment. Pure constants can flow through calls and discards as
range operands. Strings always consume one logical operand and two machine
operands. The emitter charges plan work, literal bytes, data growth and WAT
output growth. It rechecks action node identity/operators, control-marker
order and baselines, bindings/temporary kinds, target signatures and pattern
child ordering before emitting.

At runtime the initializer wrapper runs first. Each reached string write
passes one pointer and byte length to ABI v2, even for an empty range.
The [adapter](core-abi.md#stdout) opens one stream per nonempty range,
uses transfers of at most 65,536 bytes and waits for completion. An
uncaught failure returns tag 1 and skips subsequent writes. The
[execution checks](../../tests/glia/emission/strings.rs) compare actual
core calls, component output and a separate counted adapter replay.
Run `make test-glia-stage` and inspect `target/glia/hello-world.*` and
`target/glia/string-bindings.*`.

## Scalar comparisons and conditionals

The checker records `bool` values, signed i32 comparisons, string equality
by decoded UTF-8 bytes, and expression-valued `if`. Checked IR retains each
compare operator span and exact join occurrence. A conditional retains both
exact joins: condition and true arm at the prefix span, then the false arm at
the whole span. Both joins preserve static effects from both arms, including
effects in an arm that never runs. The [IR and plan checks](../../glia/frontend/src/ir/tests.rs)
cover both planners and ordered occurrences.

The shared planner specializes functions by origin, concrete parameter/result
representations and lexical parent across scalar, byte, string and ground
managed types. Comparisons evaluate left, then right, once. i32 comparisons emit signed
Wasm comparisons. Unit equality and inequality produce constants after both
operands run. Optional bytes compare as i32 values because each byte has
its own encoding and only 256 denotes absence. String `==` and `!=` call one private `$bytes_equal`
helper, added only when string equality is reachable. The helper compares
the exact decoded UTF-8 bytes, including empty and multibyte values. It
reads command data memory. Commands with I/O and string equality use the
existing `glia.data.v2` memory import. Import-free comparison commands
define one private memory, as core ABI v2 permits.

A conditional evaluates its condition once before one structured Wasm
`if`. Only the selected arm runs at runtime. Both arms remain statically
planned and emitted, so unselected calls, writes, typed failures and
literals keep their identities and resource charges. Unit results use no
block result, one machine scalar uses `(result i32)`, and text uses
`(result i32 i32)`. Bool values use i32 zero and one. Distinct binding identities keep
branch-local bindings from leaking into outer scopes. Suspended comparisons,
suspended arithmetic and block nesting are checked at each `else` and `end`.

The emitter validates shared marker node identity, kind, phase, stack
baselines and stack types, plus comparison operands. Its charged scan accounts
for live operand stack entries, control frames, locals, binding/temporary
entries, emitted instructions and private helper instructions. Unselected
branches retain their static import and data requirements. The
[ordinary Cell checks](../../tests/glia/emission/branching.rs) observe exact
write ranges, actual function invocations, arguments, results, condition
once-only evaluation, and unselected effects that never run.

## Boolean short-circuit

The checker represents `&&` and `||` as an explicit `Expression::ShortCircuit`
with exact operator and operand spans. Both operands are checked as `bool`
in source order and the result is `bool`. The effect occurrence joins the
left operand and then the right operand at the full node span, including
effects that a selected runtime path would skip. Checked IR retains
`Op::ShortCircuit` with the operator kind, exact operator and full-node
spans, original operand identities, the ordered join and both static
effects. It never desugars short-circuit nodes into conditionals.

The planner emits an explicit short-circuit region after evaluating the
left operand once. A structured Wasm `if (result i32)` consumes that Bool:
for `&&`, the true branch evaluates the right operand and the false branch
pushes zero; for `||`, the true branch pushes one and the false branch
evaluates the right operand. Both branches are statically planned and
emitted, but only the selected branch executes. Typed failure in the left
operand returns before the branch; failure in the selected right operand
propagates without executing later actions or replaying prior effects.
Nested short-circuit regions and outer conditionals use checked frames; local
bindings remain checked entries in the function scope.

The emitter validates shared node identity, operator-consistent constant
phase, branch baselines and stack types. Its charged scan reserves live
operand stack entries, control frames, binding/temporary entries and emitted
instructions; unselected branches retain their static import and data
requirements. A pure Boolean
short-circuit command remains import-free and memory-free. The
[ordinary Cell probes](../../tests/glia/emission/short_circuit.rs) verify
skipped and selected right operands, nested left associativity, pipe
precedence, static purity rejection, failure prefixes and independent
invocation observations that skipped helpers are never called.

Static effects and purity include both operands even when the right branch is
skipped; execution is left-once/right-selected without replay. This slice
makes no installed, collection-lowering, representation or authority claim.

## Forward application

The [shared planner](../../glia/frontend/src/ir/specialize.rs) lowers each
pipe stage in input-first order. It suspends the evaluated input on the
machine stack, evaluates stage construction once, then invokes the stage
transformation on the saved input before evaluating the next stage. Named
functions, aliases and callback literals use shared private specialized
bodies with hidden capture parameters when needed; a literal callback body
with captures remains `Unsupported` at its stage span. Callback body effects
run only on invocation. A stage construction expression may contain local
`let` initializers and effects; its result must resolve statically to a
supported closed function or callback.

Each stage keeps its exact checked `PipeStage` identity, operator and
cumulative spans, application occurrence and inner and outer joins; the planner
validates these and both planners produce identical actions. The emitter
validates suspended input kind, target body signature, result kind and operand
stack state; callback formals and locals are part of each function's checked
parameters and locals. Typed failures from input evaluation, stage
construction or a callback body return early and skip all later stages.
Unsupported dynamic targets, partial applications and capturing literal
callbacks return `Unsupported` at the stage span; named stages share the
general function capture lowering.

The charged scan accounts for live operand stack entries, control frames,
argument/temporary storage, binding/temporary entries and emitted instructions.
Emission limits include pipe callback formals and locals.
[Ordinary Cell probes](../../tests/glia/emission/pipe.rs)
observe input, stage-construction and callback write ranges, actual direct
stage calls, arguments and results, left associativity, failure prefixes and
unselected effects that never run.

## Byte input

The [reader](../../glia/frontend/src/ir/command/read.rs) adds one
`glia.command.v2.read` import and one private helper to a command with
a reachable read. Input and output use the same memory. A read-only
command needs no stdout import. When a command has a reachable read, the
wrapper emits one cursor reset before root initialization, so a reused
instance starts from fresh input. Initializers and the entry share the
invocation's cursor and one 4 KiB refill area at `[32,4128)`. The adapter owns
offsets 0 through 15.
Writes use offset 16 and leave prefetched input intact.

The caller consumes the confirmed prefix before requesting another
transfer. On an empty buffer it asks for up to 4,096 bytes once. Any
positive count supplies a byte immediately. The helper loads unsigned
bytes and maps EOF to the same private 256 used by `Byte::of_i32`.
A result of −1 propagates to the requesting `ReadOrFail` site.
The supported subset has no handler, so that operation returns command
failure before any subsequent action. The [ABI adapter](core-abi.md#stdin)
owns terminal status, stream completion and cleanup. Future source range
reads must drain this same cursor before a direct transfer.

## Bounds and failures

The three lowering phases debit one work counter. The builder charges
expression, definition, alias-resolution, join and pattern traversal, with
indexed ordinary-alias membership and permitted callee-expression membership. The planner charges actions, graph
observations, indexed edge/action scans, indexed context-binding lookups, type
traversal worklists, queued capture/failure work and buffer growth; pending
counts queued bodies plus scheduled tasks at both body and task enqueue sites,
and worklist or task storage is charged before allocation. The emitter charges the definition scan,
binding/temporary table initialization, each function, action validation and
emission, formatted output bytes and possible buffer copies. The first pass
declares locals; the second installs bindings at their stores. An owner index
distinguishes activations in a single scratch table.

Emitter scratch accounts for peak live machine locals, binding and temporary
entries, operand stack entries, control frames and pattern work at 16 bytes
per entry; pops, truncations, frame completion and pattern-task completion
release claims. This includes unit-only control flow and transient pattern
storage. Final text, data and temporary output buffers are excluded from
scratch and governed by the separate output/stage ceiling. The scratch
allowance also excludes retained analysis, checked IR and plan. The builder
bounds wrapped text separately and the assembler independently bounds
encoded component bytes.

Arithmetic and comparison actions check their node operator and operand kinds.
Conditional frames check shared node identity, result kind, else phase and
stack baseline. Short-circuit frames check node identity, operator-consistent
constant branch, else phase and baseline. Match frames check node identity,
sequential arm markers, subject kind, arm result and final result; pattern
steps check the planned value/layout and child ordering before field access.
Pipe suspend and call actions check the suspended input kind and target
signature/result. Bindings and temporaries check kinds before loading or
storing.

`Failure` identifies the phase. Source checking precedes this API.
Unsupported checked forms retain their lowering error. Exhausted work,
capacity limits, allocation failure and invalid internal plans have
distinct errors. Failure drops private buffers and returns no text.
A caller can retry from the same analysis with a fresh allowance.

## Comparison for [#1096](https://github.com/wetware/ww/issues/1096)

For San Antonio's pure scalar command comparison, reuse `core_wat` before the
[builder](../../glia/driver/src/builder.rs). Encode the returned text and
invoke the core export in a fresh instance with no imports. This boundary
needs a WAT encoder, but no WASI command wrapper, driver or Executor.
The installed command path can instead wrap and assemble the same text.
Measure encoding, instantiation and execution separately. A doubling family
has linear static call counts and exponential dynamic calls. Compiler limits
cannot replace execution limits.

For a persistent phrase such as a later use of an earlier binding, a
checked IR evaluator could retain a value without replaying initialization.
Reinvoking this command repeats the entire initializer prefix.
The completion tag carries no phrase value. Compare retention and
exactly-once effects before choosing a phrase boundary. Persistent ownership,
captures, dynamic callbacks and browser hosting remain
outside this command API.

## Frontend Cell

The [ordinary WASI P3 command](../../glia/frontend-cell/src/lib.rs) reads
one UTF-8 source file from stdin. It waits for successful stream completion,
then checks revision 1 with the [command prelude](../../glia/frontend-cell/src/prelude.rs).
Revision 4 extends the original revision 2 byte signatures with
`IO::write_string`. The IR recognizes each exact revision and its
corresponding text. The ordinary declaration sites remain at revision 3.
Native qualification uses the same selection. The Cell uses guarded capture planning and
conservative join retention. These revisions identify sources within
this image. They do not authenticate a library or grant runtime authority.

The checker and [checked IR](source-analysis.md#byte-command-ir) accept
[byte echo](../../tests/glia/conformance/m1/echo-byte.glia) and
[a greeting](../../glia/frontend/tests/fixtures/emission/greeting.glia).
The [byte planner](source-analysis.md#byte-write-specialization) and
emitter support both commands. Reverse conversion, general callbacks
and effectful named helpers remain outside the executable subset.
Digit operations and pair projections belong to separate checker profiles.

Checking and `core_wat` share a [10 million unit work allowance](../../glia/frontend-cell/src/profile.rs).
Parser limits apply separately. The input reader uses fallible growth up
to 1 MiB and a 16 KiB read buffer. The component declares a 128 MiB
linear memory maximum.

The frontend drops the source and analysis before transferring the owned
WAT on stdout. Compiler rejection produces no stdout and sends a diagnostic
of at most 1 KiB on stderr when available. Discard all bytes on a failed
transfer, cancellation, unsuccessful exit or unconfirmed cleanup. A failed
final flush can leave a complete module in the receiver's buffer.

The frontend needs no tool grants. The [reference harness](../../tests/glia/emission/qualification.rs)
can still pass its output to the driver fixture and assembler for comparison.

## Driver Cell

The [driver](../../glia/driver-cell/src/lib.rs) reads one mode argument
and one bounded stdin stream. The provisioner selects the mode and supplies
the exact named Executors in the bootstrap graft.

| Argument | Input | Grants | Stages |
|---|---|---|---|
| `source` | Glia, at most 1 MiB | `glia.frontend`, `glia.assembler` | Frontend → `build_command` → assembler |
| `wat` | Core or component WAT, at most 8 MiB | `glia.assembler` | `prepare_wat` → assembler |

For `--from-wat`, the caller passes opaque input. The [driver
builder](../../glia/driver/src/builder.rs) uses the existing `wast` lexer
to recognize a component header past comments and annotation groups.
It forwards component text unchanged. All other input goes to the ABI v2
core builder, including bare module fields. A builder rejection launches
no tool. An assembler rejection is final. Source mode always requires
core WAT from the frontend.

The driver resolves all roles before dispatch and supplies a fresh empty
membrane to each child. The [stage runner](../../glia/driver/src/lib.rs)
pumps input and drains both output pipes concurrently with the process wait.
Each stage must finish all transfers, exit successfully and produce nonempty
output before the next stage starts. Core WAT, wrapped WAT and the binary
each have an 8 MiB limit. The driver relays up to 16 KiB of stderr per
stage with a truncation marker. More than 8 MiB of diagnostics fails a stage.

The [assembler](../../glia/assembler/src/lib.rs) validates the encoded
component, import profile and command export on every route. The driver
forwards those exact bytes on stdout and marks completion only after a
successful transfer. Treat the bytes as a candidate. The provisioner owns
tool identity, outstanding launches, cancellation, private waits, cleanup
and the final live-generation check at acceptance. Retirement can invalidate
a candidate even after driver success. Execution requires independent
authorization. The driver receives neither a loader nor an Executor for
the generated command.

## Verification

`cargo test --locked --offline -p glia-frontend --lib ir::tests` and
`cargo test --locked --offline -p ww --test glia_stage compiler::` check
independent resource limits, malformed plans/control markers, alias cycles,
failure injection, exact retries, read-cursor reuse, deterministic WAT,
sharing and execution across scalar, byte, string and managed paths. The
small-stack checks are native debug observations through lowering and
emission; they do not establish a release Wasm threshold. `make test-glia-stage` runs the
[fixture matrix](../../tests/glia/emission/mod.rs) through the existing
builder, assembler and Cells. The [oracle](../../tests/glia/emission/oracle.rs)
checks actual arguments, results and event order in a separate test copy.
The production artifact contains no probes. Native compilation supplies
the byte comparison. The [test provisioner](../../tests/glia/command_driver.rs)
uses fixed-epoch, method-restricted grants. The harness compares the three
routes byte for byte and separately loads the source-mode result for execution.

The [write tests](../../tests/glia/emission/write.rs) capture the source,
core WAT, component WAT, binaries, stdout, stderr and status under
`target/glia/greeting.*`. They compare the unmodified component with a
source edit and inject transfer and completion failures at each write.
A separate [core replay](../../tests/glia/emission/write/oracle.rs)
records actual ABI calls and injects each failure tag. Only a test copy
imports probes to expose operands and intermediate results.

The [echo tests](../../tests/glia/emission/echo.rs) compile the unmodified
M1 source once through the production driver. The Host separately loads
the exact same component for each run. Input arrives after the spawn reply.
Read `target/glia/echo-byte.{glia,core.wat,wat,wasm}` and the
`echo-byte-{00,ff,eof}.{stdout,stderr,exit}` observations. The core text
is a native reference checked against the embedded module. The separate
measurement image cannot supply the executable. The [core oracle](../../tests/glia/emission/echo/oracle.rs)
checks actual bulk requests, returned counts and writes. The
[Cell controls](../../tests/glia/stdin/controls.rs) exercise early return,
failed input completion, failed output and cancellation.

After building the fixtures, run
`cargo test --locked -p ww --test glia_stage -- --include-ignored --nocapture`
to see per-stage timings and fuel. The `exact` column distinguishes settled
fuel totals from lower bounds. A separate `measure` build reports linear
memory pages, peak simultaneously requested heap bytes and compiler work
on stderr. The harness compares its WAT with the same native reference
and excludes this replay from production timings.

The `driver` rows record the case, mode, iteration, elapsed microseconds,
settled fuel across the finite-lifetime Cells and child stream calls.
The `replay` rows come from separate measurement images. The `stage` rows
give the child name, input bytes, output bytes and elapsed microseconds
through wait. The `heap` rows give the Cell name, pages, peak and cumulative
requested heap bytes, then stdin and stdout microseconds. The frontend
includes the same counters in its `meter` row. Pipe timings include waiting
and completion. Do not add them to stage latency or sum separate heap peaks
as a simultaneous measurement.

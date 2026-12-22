# Glia language specification

Glia programs use ML-family source syntax to express typed computations that run in Wetware Cells. This specification defines observable language behavior for the Rust seed and its Glia-written successor. The first command profile covers a subset. The full language also admits programs that require closures, recursive data, scoped handlers, or service bindings.

**Status.** The maintainer ratified the first-command contracts on December 3, 2026 and the revised stdin and stdout ABI on December 16. A requirement here describes what a conforming implementation must do. See the [language design record](language-design.md) for target syntax, proposed clarifications and research boundaries. The [roadmap](https://github.com/wetware/ww/issues/864) tracks partial implementation and qualification. The [decision log](decisions.md) records the evidence, unresolved decisions and owners. The [conformance corpus](../../tests/glia/conformance/README.md) records the checks. The [Banjul evidence](evidence/README.md) records what actually ran.

The [first command contract](command-contract.md), [core ABI v2](core-abi.md) and [frontend contract](frontend-contract.md) specify the common implementation target for #865 and #866.

## Source, values and evaluation

Use immutable `let` bindings, functions (`func`), ordinary application, and an explicit command entry point `main ()`. When `main ()` returns unit normally, the command succeeds. Returning unit emits no output. A binding evaluates its right-hand side once. Each reference denotes the resulting value. A function value captures its lexical bindings. Creating the function delays evaluation of its body until invocation.

For example, the following computation writes the first digit it reads twice. The binding for `write` constructs a partial application. The read occurs once and each invocation writes once.

```ocaml
let emit x unused = perform IO::write_i32 x

let main () =
  let write = emit (perform IO::read_digit ()) in
  let _ = write () in
  write ()
```

The ML examples use the corpus notation. Operation names in examples denote declared fixture operations. The frontend contract defines the first-profile grammar. Later fixtures preserve historical spellings for features outside that grammar. Follow the [target surface](language-design.md#ratified-surface) for new examples.

| Expression | Evaluation rule |
|---|---|
| `let x = e in b` | Evaluate `e`. On success evaluate `b` with `x` bound to the value. A failure escaping `e` skips `b`. |
| `func x -> b` | Produce a function. Retain the bindings needed by `b`. |
| Application with too few arguments | Evaluate the supplied argument expressions now and retain their values. The resulting function accepts the remaining arguments. |
| Application completing the argument list | Invoke the body with the captured environment and supplied values. Each invocation executes its own body effects. |
| `Module::name` | Refer to the named module member. A function-valued member follows ordinary application rules. |

In particular, a function body can return another function. Evaluating that body and invoking the returned function are separate events. Bounded specialization may eliminate an allocation or inline a call only if these evaluation rules still hold.

The intended language admits recursive algebraic data types (ADTs), constructor patterns and ordinary recursion. Require exhaustive matches and irrefutable `let` patterns. For example, `let (x, y) = p` can bind both components of a pair. `let Some x = lookup k` would leave absence unhandled. Matching `Cons (x, xs)` can bind `x` and `xs` and recurse on `xs`. A function may return a closure over a runtime argument. Modules have value members and use `Module::name` qualification. First-class modules are deferred.

## Types and effects

Infer types using Hindley–Milner inference. At a generalizable `let`, quantify type variables free in the inferred type and absent from the environment. Uses of the binding can instantiate its scheme independently. The initial value restriction is conservative. An explicit-argument function definition such as `let g x = f a x` can generalize its eligible type variables. A function literal is a value even when its body has effects. Binding a partial application with `let g = f a` keeps its type variables monomorphic, even when evaluating the partial application is pure. An effectful computation executed once to obtain a value likewise cannot acquire a fresh polymorphic instantiation at each use.

Write `Γ ⊢ e : T ! ε` for an expression of type `T` whose evaluation can perform the effects in row `ε`. In judgments, `A →{ε} B` denotes a function with argument type `A`, result type `B`, and latent effects `ε`. Braces and row variables describe semantics independently of source notation or row representation.

- If `Γ, x:A ⊢ b : B ! ε`, then `Γ ⊢ (func x -> b) : (A →{ε} B) ! ∅`.
- If `f : A →{ε} B ! φ` and `a : A ! α`, then `f a : B ! (φ ∪ α ∪ ε)`. Here the call invokes that arrow's body. Staged applications account for the effects of each stage separately.
- If `Γ ⊢ e : A ! α` and `Γ, x:scheme(A) ⊢ b : B ! β`, then `let x = e in b : B ! (α ∪ β)`. The value restriction determines the scheme.

A higher-order helper inherits the effects of each callback it invokes. Passing a function as a value does not itself invoke the callback. For example, a user-defined `map` that applies the same callback to both elements constrains those elements to one input type. In general a pair has two independent component types. In curried form the example has this schematic signature.

```text
∀ a b ε. (a →{ε} b) →{∅} ((a × a) →{ε} (b × b))
```

Mapping a pure increment has an empty effect row. Mapping a callback that writes to stdout adds output to the caller's row. The call to `map` and the callback calls both use ordinary application. Renaming `map` preserves the judgment. `perform` invokes a declared primitive or library operation and contributes the operation's declared effects. A call to an ordinary function that uses `perform` needs no marker.

A pinned `!pure` signature requires an empty residual effect row, including effects inferred through callees. A compiler must reject an incompatible signature during source checking and identify the offending source location and effect. A pure function may diverge. A proof of termination requires a separate argument.

## Failure, handlers and arithmetic

Failure alternatives are typed and visible through composition. If a computation of type `A` can fail with `F`, `attempt` returns a `Result` with a success value of type `A` or an error value of type `F`. It removes the handled failure from the row. Output, private state, RPC, suspension and other unrelated effects propagate. A private state write completed before a caught failure persists. Catching the failure does not roll back that write. Recovery code can inspect the error and choose a fallback. This rule also applies when failure arrives after suspension.

The nearest active scoped handler interprets a declared operation within the handled computation. A suspended request keeps its handler context even when another request enters the same object. A resumption continues the suspended computation at the operation site and may run at most once. A wholly local handler can discharge the handled effect. Operations the handler performs externally still contribute to the surrounding effect row. For example, a mock clock that returns a fixed value may permit `!pure`. A handler that writes the sample to stdout contributes output. The language does not require a particular stack layout or static encoding for resumption ownership.

| Signed i32 operation | Observable result |
|---|---|
| Ordinary addition, subtraction and multiplication | Compute modulo 2³² and interpret the resulting bits as a signed i32. For example, `2147483647 + 1` yields `-2147483648`. |
| Explicitly checked addition | Return the representable sum on success. Signal a typed overflow failure when the mathematical sum lies outside the signed i32 range. |
| Signed division with a representable quotient | Truncate toward zero. For example, dividing −7 by 2 yields −3. |
| Zero divisor | Signal typed division-by-zero failure, recoverable by `attempt`. |
| Minimum i32 divided by −1 | Wrap to the minimum signed i32, `-2147483648`. The division succeeds. |

## Cells, authority and ordering

A Cell executes one computation at a time. When a computation genuinely suspends, another request can enter the same Cell, including a request on the same object. Reading or writing private mutable state contributes a state effect. Neither operation suspends. Independent Cells can execute in parallel.

E-order preserves the order in which one sender initiates successive calls on the same capability reference, including when a promised reference resolves along a supported transport path. The receiver may complete the second call while the first is suspended. Independent references have no common total order. A caller can send a dependent request to a capability promised by an earlier call before the first reply arrives. For example, send `size` to the file promised by `openFile`, then await the size answer. An await may suspend. Resolve, reject and cancel paths must consume a parked resumption at most once. A rejected promised capability can cause the dependent call to fail. See the [Wetware RPC transport](../rpc-transport.md) and the [Cap’n Proto protocol](https://github.com/capnproto/capnproto/blob/master/c%2B%2B/src/capnp/rpc.capnp).

The seat fixture illustrates the boundary. A acquires the last seat by recording `Held A` before awaiting payment. While A is suspended, a status request observes `Held A` and B's reservation fails. Only A sends a payment authorization. On approval A checks ownership again and records `Sold A`. The application defines how to release a hold after a definite decline or reconcile an indeterminate payment. Single-threaded execution supplies neither rollback nor transaction isolation across suspension.

Execution and network operations require explicitly granted object capabilities. An effect signature, path, source program or artifact conveys no execution or network authority. A compiler can return bytes to its caller. Starting those bytes requires a separate grant. Wetware supplies the Cell's ordinary WASI substrate, including command streams, independently of node-control authority. See the [guest interface](../api/wasm-guest.md).

## Maps and lifetime

See [persistent collections](language-design.md#persistent-collections) for equality and traversal and the [R3 library](language-design.md#r3-library) for callback semantics.

A resident immutable `Map` supports pure lookup. A lookup in a `SharedMap` may resolve shared blocks using explicit authority. A missing key and an unavailable block are distinct outcomes. Materialization can fail while obtaining data. Successful materialization produces a resident value whose subsequent lookups require no resolver reads.

A CID identifies content. Retention during handoff, remote availability, and release of references require explicit protocols or agreements. A local heap layout, an external calling convention, and a canonical encoding of stored blocks serve different consumers. The language does not identify them. The one-machine shared-map experiment provides no cross-host retention guarantee.

## Interactive phrases

The [submission rules](frontend-contract.md#interactive-submission) distinguish editing from evaluation.

A shell session keeps the environment from each successful phrase. An effectful binding executes once. With a granted worker, `let p = spawn worker` followed by `wait p` observes the process created by that binding. A failed or unauthorized phrase reports a diagnostic and preserves earlier successful bindings. This makes no promise to undo external work that occurred before failure. Each session owns its bindings and handles. Closing the session releases its owned resources through the ordinary capability lifecycle. Interpretation, compilation, and caching must preserve these observations.

## Pipelines and incremental I/O

This section defines behavior for profiles that support these facilities.
The [first-command grammar](frontend-contract.md) and its
[five bootstrap entries](command-contract.md#source-operations) remain
unchanged. The same source rules apply at a prompt and in a compiled file.
A named transformation can move between them under the same module snapshot,
profile and grants. These decisions make no claim of installed support.

### Forward application

`input | transform` evaluates `input` once, then `transform` once, then
invokes the resulting function on the input value. An escaping failure
skips all remaining steps. Ordinary application still evaluates its callee
first. Rewriting the pipe as `transform input` would reverse the two
operand evaluations.

The single bar associates to the left. A double bar denotes short-circuit Boolean disjunction. Application, arithmetic and comparisons
bind more tightly where supported. The pipe belongs inside a binding's
right-hand side. Thus `x | f a | g` first evaluates `x`, then evaluates
`f a` by ordinary staged application, applies that result to the value of
`x`, then evaluates and applies `g`. A partial application supplied as a
stage follows the existing value restriction. No intermediate value gains
a polymorphic scheme through the pipe.

For `input : A ! α` and `transform : (A →{ε} B) ! β`, the result is
`B ! (α ∪ β ∪ ε)`. Retain both operand spans, the pipe location, each
intermediate judgment and ordered effect occurrences. Equal effect sets do
not determine evaluation order. Report a type mismatch at the incompatible
stage using the preceding result and expected input. Internal temporaries
must stay out of source diagnostics.

### Library and authority

Prefer configuration, callbacks and destinations first, with the data
being transformed or consumed last. This convention supports ordinary
partial application. It introduces no argument reordering rule.

Ship reusable algorithms as inspectable Glia source wherever expressible.
Keep representation operations, language semantics and provider adapters
at their existing boundaries. The compiler and shell select one authenticated
library snapshot per compilation or session. Importing a module grants no
authority. Do not silently rebind live values to an updated library.

In profiles with explicit stream handles, the environment may prebind
`stdin` and `stdout` as values for the supplied input and output capabilities.
The library supplies their interfaces. The command profile retains its
existing byte operation syntax. The shell owns command-entry input separately.
A program receives only its supplied input. Sharing a terminal requires an
explicit handoff with defined return and cancellation behavior.

### Demand, effects and lifetime

Constructing a deferred transformation evaluates its arguments normally,
including any effects of constructing a callback. Construction alone does
not pull input or invoke the callback on elements. Consumption accounts for
source effects, observable cursor changes, invoked callback effects and sink
effects, including suspension and typed failures. A consumer that can read
a live input cannot become pure by wrapping it in a transformation.

Process incrementally with bounded buffering and downstream backpressure.
Allow bounded read-ahead. Stop demanding upstream work when the consumer
finishes. Never run callbacks for elements beyond the requested logical
prefix. Preserve the unread suffix according to the reader's ownership
contract. A retained live cursor continues from its current state across
phrases. Aliasing a handle cannot reopen or replay the underlying input.
An immutable collection can independently supply fresh traversals.

Release owned buffers and pending operations on termination or cancellation.
Respect caller ownership of supplied handles. A failed phrase cannot undo
effects already observed. Session teardown releases session-owned resources.
The [command I/O contract](command-contract.md) still governs the shared
cursor, short reads, sticky EOF, buffered bytes before terminal failure,
and transfer completion. Preserve each explicit byte write and failure
boundary. Use explicit contiguous operations for bulk output. Never retry
a failed write implicitly, even after partial visibility.

### Text and open questions

Bytes are arbitrary octets. Text is valid UTF-8. Rune is a distinct validated
Unicode scalar value. Strict decoding produces runes in source order. The
decoder can preserve the original half-open byte span of a rune across chunk
boundaries. A rune represents one scalar. Grapheme boundaries and public
text indexing remain separate decisions. Strict decoding retains
incomplete sequences across short reads and reports malformed input and a
truncated final sequence explicitly. Preserve a transport failure as such.
Chunk boundaries alone must not change decoded values or record boundaries.

#### Whitespace splitting

General-purpose whitespace splitting defaults to the Unicode
`White_Space` property from the Unicode version pinned by the compatibility
profile. Classify decoded runes against that property. Explicit ASCII
splitting remains available. The separate `wc` qualification control uses
HT, LF, FF, CR and SPACE. It treats VT (U+000B) as payload. The
[POSIX-locale `space` class](https://man.archlinux.org/man/isspace.3.en) includes VT. The choice of compatibility version and the public names and
signatures remain open. See the [versioned Unicode property data](https://www.unicode.org/Public/17.0.0/ucd/PropList.txt).

#### Candidate record policy

The reference model recognizes LF and CRLF, and keeps bare CR as payload.
Each delimiter closes one record, including an empty one. Clean EOF closes a
nonempty unterminated record. Empty input and a trailing delimiter add no extra
record. A logical line exposes its payload. A lossless record retains its
original terminator and byte span so a consumer can reproduce the accepted
input. Output normalization requires an explicit request in this model.

Prefer scalar-first CR lookahead in the record candidate. The candidate limit
counts payload bytes. At a full payload, the model keeps CR pending until
LF completes a delimiter, a valid non-LF scalar or clean EOF classifies CR
as payload, or a decoding or upstream failure ends the record.
Completed records remain visible. The model latches failure without draining.
Scalar-first lookahead can consume a non-LF scalar before reporting oversize
at the preceding CR. Malformed lookahead can consume the offending byte.
The shared view retains unread bytes across early stop. After failure, the
model retains the unread suffix without returning it through the failed view.

#### Qualification and open decisions

The [native fixtures](../../tests/glia/text/README.md) compare scalar and
failure observations across chunkings, including valid output before failure.
They check source byte positions, bounded model state, exact-limit lookahead
and resumption through an alias. Command and shell parity, integrated memory
bounds and installed cancellation during a suspended read still require
qualification. The [archived pipe-backed investigation](../../tests/glia/text/suspended-read/README.md)
checks shared aliases and caller-owned input. A separate Wasmtime 47.0.3
component probe checks retained P3 input without the installed shell.

#### Retained-read recovery

While required provider evidence can still arrive, overlapping demand through
any alias returns busy. Resumption requires affirmative evidence of exact
progress and independent confirmation that the interrupted operation can no
longer consume or deliver input. Correlate both observations to that
operation. Preserve confirmed bytes, decoder carry and partial records
needed to continue.

Definitive loss of required evidence or explicit abandonment of
reconciliation permanently invalidates the shared cursor. Every alias
returns the same stable typed failure. A timeout alone establishes neither
evidence loss nor cleanup. Application policy may abandon reconciliation
after a timeout. Abandonment leaves all outstanding resource charges in
place until independent cleanup confirmation. Late evidence may settle
cleanup but cannot revive an invalid cursor. Never retry uncertain effects
automatically or silently reopen or bypass the cursor. Preserve unrelated
session bindings and caller-owned handles. Caller ownership gives no
guarantee about the underlying cursor position or raw suffix handoff.

The pinned Wasmtime 48.0.11 fixture used the ordinary Wetware Cell builder.
It separately observed canonical read settlement, provider source release
and filesystem completion. Provider read-ahead can advance underlying input
beyond the guest's confirmed cursor. The fault model exercised stale replies,
lost evidence, disposal and bounded admission. Installed shell qualification,
provider-specific evidence of definitive loss and deployed resource budgets
remain open. Browser B.3 remains parked.

Public helper names and signatures, diagnostic representations, numeric
record limits, disposition of consumed lookahead and raw-reader handoff
remain provisional. Stream representation, effect encoding, byte
construction, indexing, buffer sizes and flush policy remain under their
existing investigations. See the [decision log](decisions.md#pipelines-and-streams).

## Delivery profiles and non-goals

| Profile | Required boundary |
|---|---|
| First command, #865/#866 | Editable ML source, immutable bindings, functions, ordinary application, i32 arithmetic, explicit command I/O, HM and transitive effect inference, a user-defined higher-order helper, partial application and pinned purity. Compile once, run the same bytes on two distinct post-spawn inputs, and reject invalid source with a useful diagnostic. Include checked operations and their edge cases as each operation enters the subset. |
| Subsequent language and shell work, #869–#871 | Qualify heap and frame representations. Support escaping closures, recursive ADTs, pattern matching, recursion and parser libraries. Exercise typed failure composition. Deliver persistent shell phrases after the command path. |
| Services and data | #872/#873 cover real bindings, pipelined calls, scoped handlers, state and one-shot asynchronous execution. #698 tracks shared collection and retention research. The first command needs neither. |
| Verification and downstream users | #874 reuses the source corpus for self-hosting. #875–#877 exercise independent programs and distributed protocols. Executable tests are required. Optional proof tooling under #878 can address additional obligations for a small reasoning core. |

The first compiler may specialize a bounded set of statically known calls and pairs. It must diagnose a valid program beyond its supported lowering subset as unsupported. A compiler cannot silently change call timing, infer purity from specialization alone, or classify general closures as invalid Glia. WasmGC, heap representation, closure and suspended-frame layouts, HAMT details, distributed garbage collection and proof backends remain separate decisions.

The #865 driver accepts compatible core WAT through the shared builder or complete component WAT directly. The assembler produces a validated portable command. #866 must emit checked core WAT against [ABI v2](core-abi.md) and route byte and range reads through [one caller-managed reader](frontend-contract.md#stdin-lowering). Explicit source reads and writes must survive lowering. A returned core integer does not implicitly print or set the command's exit code. #865 must show the mapping to the async `wasi:cli/run@0.3.0` result, validate imports, and diagnose incompatible signatures and modules. The language does not prescribe the scalar ABI used at Banjul.

Checkpoint A uses separately authorized compiler, assembler and execution steps. Checkpoint B adds signed FHS packaging and the installed CLI under #867/#868. Accepting this specification does not begin either checkpoint. The [roadmap](https://github.com/wetware/ww/issues/864) retains the explicit sprint handoff.

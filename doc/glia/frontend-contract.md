# First frontend and persistent phrase checking

[The language specification](README.md) defines HM inference, transitive effect
inference and the conservative value restriction. The maintainer accepted the first-profile grammar,
operand order and atomic checking rules below. The [conformance corpus](../../tests/glia/conformance/README.md)
records the expected observations for the first command and later session profiles.

## First command grammar (#866)

Use the existing ML fixtures as the parser's first input language. This EBNF
uses braces for repetition and brackets for optional text. The parser consumes
a complete file, prelude or interactive phrase.

```ebnf
file       = { [ "pub" ] definition | family }
phrase     = definition | expr | family { family }
family     = ( "type" | "pub" "type" [ "opaque" [ "(" "eq" ")" ] ] ) lower
             [ "<" variable { "," variable } ">" ] "{" variant { variant } "}"
variant    = upper [ field ]
field      = variable | "()" | "(" field { "," field } ")"
           | [ upper "::" ] lower [ "<" field { "," field } ">" ]
variable   = "'" lower
definition = "let" binder [ parameter { parameter } [ "!pure" ] ] "=" expr
           | "let" "rec" function { "and" function }
function   = identifier parameter { parameter } [ "!pure" ] "=" expr
binder     = identifier | "_"
parameter  = binder | "(" ")"
expr       = definition "in" expr | "func" parameter { parameter } "->" expr
           | "let" ( tuple_pat | ctor_pat ) "=" expr "in" expr
           | "match" expr "{" arm { arm } "}"
           | "if" expr "then" expr "else" expr | pipe
pipe       = or { "|" or }
or         = and { "||" and }
and        = compare { "&&" compare }
compare    = sum [ comparison sum ]
arm        = "case" pattern "->" expr
pattern    = binder | ctor_pat | "true" | "false"
           | tuple_pat | list_pat | "(" pattern ")"
ctor_pat   = [ upper "::" ] upper [ pattern ]
tuple_pat  = "(" pattern "," pattern { "," pattern } ")"
list_pat   = "[" [ pattern { "," pattern } [ "," ".." binder ] ] "]"
comparison = "==" | "!=" | "<" | "<=" | ">" | ">="
sum        = product { ("+" | "-") product }
product    = unary { "*" unary }
unary      = "-" unary | apply
apply      = ( atom | "perform" name atom ) { atom }
atom       = "None" | "Some" atom
           | name | integer | string_literal | bytes_literal | "true" | "false"
           | "[" [ expr { "," expr } [ "," ".." expr ] ] "]"
           | "(" [ expr { "," expr } ] ")" | map
map        = "{" [ map_entry { "," map_entry } ] "}"
map_entry  = expr ":" expr
name       = identifier [ "::" identifier ]

prelude    = { "operation" name ":" type "->" type "!" "{" effects "}" }
type       = [ "Option" ] identifier
effects    = [ effect { "," effect } ]
effect     = identifier [ "(" identifier ")" ]
```

Identifiers match `[A-Za-z][A-Za-z0-9_]*`. Reserve `let`, `in`, `func`,
`perform` and `operation`. In source expressions and binders, also reserve
`true`, `false`, `if`, `then`, `else`, `type`, `opaque`, `pub`, `rec`, `and`, `match`, `case` and
`record`. A `lower` identifier starts with a lowercase ASCII letter.
An `upper` identifier starts with an uppercase ASCII letter. These additional words remain available as members after `::`.
Recognize `!pure` as one token. `||` and `&&` are short-circuit tokens and
do not parse as two pipe stages or two applications. A `{`
immediately followed by `case` opens match arms; an ordinary `{` begins a
map literal. In a prelude signature, `Option` requires one type argument.
An `integer` uses ASCII digits. The lowercase prefixes `0b`, `0o` and `0x`
select binary, octal and hexadecimal. Hexadecimal digits can use either
case. An unprefixed number is decimal, including `077`. Permit a single
underscore between adjacent digits. Reject empty prefixes, suffixes,
invalid digits and separators elsewhere. Whitespace, including newline,
separates tokens where needed. A new top-level `let` starts the next
definition. A local `let` requires `in`. `_` discards a value.
Arithmetic operators in each repetition associate to the left. Parse
`f - 1` as subtraction and `f (-1)` as application. Keep the literal sign
and magnitude until the [contextual check](source-analysis.md#contextual-integer-checking).
An unconstrained integer defaults to `i32`. Reject out-of-range literals
before arithmetic, including `0xffff_ffff` without an unsigned or wider context.
Addition, subtraction, multiplication and signed unary negation wrap at
the selected width.

A `string_literal` is double-quoted UTF-8. Decode `\n`, `\r`, `\t`,
`\"` and `\\`. Reject other escapes, raw CR or LF and missing closing
quotes. Preserve the decoded bytes without normalization. The span
includes the quotes and uses the original source byte offsets. The
literal has type `string` and an empty evaluation row. Leave a gap
in `f "x"`. The adjacent form `f"x"` is reserved for interpolation.

An adjacent `b"..."` denotes immutable `bytes`. A space in `b "x"`
keeps ordinary function application. Byte literals accept ASCII with
the same escapes as strings and `\xHH` for one byte with two hexadecimal
digits. For example, `b"\x00\xff"` contains two bytes. Reject unescaped
non-ASCII characters, raw CR or LF and incomplete escapes. Byte literals
have an empty evaluation row. Equality compares bytes exactly. The
checker rejects mixed equality and passing bytes to `IO::write_string`.

A `map<'k, 'v>` literal unifies all keys and all values separately.
Each key must support structural equality and compatible hashing. An
empty `{}` introduces two fresh variables with the key constraint. Entries
evaluate in source order, key before value. A mismatch points to the
conflicting expression. String keys preserve decoded UTF-8 bytes.
A literal generalizes eligible variables when every key and value is
nonexpansive. See [map observations](source-analysis.md#map-types-and-literals)
for entry judgments and effect prefixes. Command IR and the scalar shell
reject map literals as `Unsupported`. Selecting lookup and update
declarations grants no runtime behavior.

Comparisons bind less tightly than arithmetic. Reject ungrouped chains.
The checker supports same-kind integer ordering and [structural equality](source-analysis.md#branching). Both `==` and `!=` require operands of
the same supported type. The result is `bool`. Evaluate operands from
left to right. An `if` requires a Boolean condition and an `else` arm.
Check both arms against the same result type. Evaluate the condition
once and run only the selected arm. Use parentheses around a conditional
as an application or arithmetic operand.

A single forward bar `|` is left-associative and binds less tightly than
application, arithmetic and comparisons. Evaluate the left expression once,
then evaluate the right stage once, then invoke its result on the saved left
value before evaluating a following stage. In `x | f a | g`, the stage
`f a` finishes ordinary staged application before the pipe invokes the
resulting function on `x`. Retain both operand spans, the pipe span, stage
judgments and ordered effect joins. Use `Analysis::pipe` or `Checked::pipe`
for ordered `PipeStep` values; each stage reuses an `Application` with the
input judgment as argument and the stage judgment as callee. A type mismatch
reports the incompatible stage span using the preceding result and expected
input. The pipe belongs inside a binding's right-hand side. Keep inline and
leading-bar multiline forms equivalent. `||` and `&&` bind more tightly
than `|` as described below.

Short-circuit Boolean operators `&&` and `||` bind more tightly than `|`
and less tightly than comparisons, arithmetic and application. Both are
left-associative and `&&` binds more tightly than `||`. Both operands must
be `bool` and the result is `bool`. Evaluate the left operand once; evaluate
the right operand only when the left does not determine the result (`true`
for `||`, `false` for `&&`). Static checking still checks both operands in
source order and joins both operand effects in that order, so `!pure`
constraints include a potentially skipped right operand. Use
`Expression::ShortCircuit` and `ShortCircuitOperator::{And, Or}` to inspect
both operands and the exact operator span; `Analysis::short_circuit` and
`Checked::short_circuit` expose the checked operand, join and effect view. A type mismatch points to the
offending operand span. In `a || b | f`, `f` receives the short-circuit
result because `|` remains lowest precedence.

Use `Some (f x)` for a computed payload. Local destructuring accepts
irrefutable patterns, including tuples and single-constructor families
with irrefutable payloads. Pattern names start with a lowercase letter
and must be unique within one pattern. Evaluate the initializer once.
All fields become visible in the body together.
A capitalized local binder such as `let Box x = v in e` denotes a
constructor pattern when `Box` names a constructor in scope. Otherwise
the checker treats `Box` as a local function. The same rule applies to
nested patterns such as `let Outer Inner x = v in e`. Parentheses around the
pattern require the constructor reading. Top-level definitions still
require a single binder.

### Nominal types in the frontend

The checker collects every type header before checking payloads or values.
This preserves initializer order. Each constructor takes zero or one payload.
A triple occupies one payload and has three fields. A nested pair has two.
Type arguments on every edge inside a recursive group must be the current
parameters in order. The rule also applies under an ordinary container.
See the [tree](../../glia/frontend/tests/fixtures/adt/tree.glia) and
[plan](../../glia/frontend/tests/fixtures/adt/plan.glia) examples.

An ordinary module exports only declarations marked `pub`. A `pub let rec`
declaration exports all functions in its `and` group. Clients qualify
constructors as `Module::Constructor`. A `pub type opaque` exposes its name
and arity. Only the owner can construct or destructure its values.
`pub type opaque(eq)` also exposes compiler-derived structural equality and
compatible hashing when the stored representation permits both. Without
the qualifier clients cannot compare these values or use them as keys.
The name `eq` remains an ordinary identifier elsewhere.
The bootstrap constructors `Some` and `None` have ordinary shadowing rules.
The separate operation prelude retains its existing `Option` signature syntax.

The command compiler constructs ground variants and wide tuples and
lowers nested patterns. Structural comparison in the tree example still
requires command equality support. The scalar shell keeps its existing
admission boundary. The opt-in `phrase::plan_algebraic` interface provides
owned operations for consumers that implement these forms. Explicit
arrow fields remain unsupported because a fresh effect row on extraction
would lose the stored function's effects. A generic field can hold a function
and retains its inferred effects. Parameter patterns remain outside the
current grammar.

### Lists and matches

An immutable list has one element type. Evaluate the elements once in
source order, followed by the optional tail. In `[x, y, ..xs]`, the tail
`xs` must be a list of the same element type. Write `first [1]` with a
gap. The adjacent form `first[1]` is reserved for indexing and rejected.
List patterns without a tail require an exact length. A final `..name`
binds the remaining list and `.._` discards it. Require at least one
head before a tail. List patterns are refutable and require a match.

A match evaluates its subject once and executes only the first matching
arm. Check all arms against a common result type. Include the subject
and all arms in static effect inference. Cover every possible value of
the subject type, even for a literal subject.

These are [source checking rules](source-analysis.md#branching),
[forward application rules](source-analysis.md#forward-application),
[Boolean short-circuit rules](source-analysis.md#boolean-short-circuit),
[list rules](source-analysis.md#immutable-lists),
[map rules](source-analysis.md#map-types-and-literals),
[option and pattern rules](source-analysis.md#options-and-local-patterns) and
[pinned collection declarations](source-analysis.md#pinned-collection-declarations).
Checked IR retains each pipeline stage, operator span, cumulative span,
ordered joins and application occurrence. The shared plan and emitter execute
scalar comparisons and expression conditionals, supported named/local and
literal pipeline stages, and closed callback literals. Pipelines evaluate
their input once and stages left-to-right; short-circuit expressions retain
explicit operator identity, original operands and ordered joins through
checked IR, evaluate the left operand once and the right only when selected,
preserve both static effects and short-circuit typed failure without replay.
Unsupported stage constructions, capturing literal callbacks and dynamic
targets remain `Unsupported`; named stages share general capture lowering.

One shared typed plan and emitter lower all checked sources, with type-directed
layouts described in [managed values](managed-values.md). They lower ground
Option constructors and exhaustive matches, Boolean/local pair patterns,
immutable pairs/projections/destructuring, ground immutable lists with
spreads and structural sharing, saturated `List::map`/`List::fold` over
closed literal or referenced callbacks, scalar arithmetic, strings, byte I/O,
pipes and `OptionByte` paths in the same program. Named functions, local
functions and referenced/literal callbacks compile to shared private bodies
keyed by origin, concrete representations and lexical parent, with hidden
capture parameters propagated from the wrapper. Captures on named functions
and `Option::fold` callbacks are supported; closed collection callback
targets that capture remain `Unsupported`. List collection declarations
remain caller-selected pinned declarations; map literals,
`Map::get`/`Map::update`, function values and non-ground runtime values
remain `Unsupported` at their source spans. This slice makes no installed
profile, map representation/profile, engine configuration, authority or
public ABI claim.

Group parameters by juxtaposition. `let f x y = body` invokes `body` when
the second argument arrives. Allow `!pure` after the last parameter to pin
the body effects. Without the annotation the checker infers the row, including callback
effects. Generalize eligible explicit-argument definitions and function values.
Keep a bound partial application monomorphic even when constructing it is pure.
The command entry is `let main () = ...` with unit body result.

Use `let rec` for direct recursion and `and` for mutual recursion. The
checker requires distinct names and at least one explicit parameter per
member. Ordinary `let` keeps its sequential scope. A local group shares
one `in` expression.

```glia
let rec even n = if n == 0 then true else odd (n - 1)
and odd n = if n == 0 then false else even (n - 1)
```

All bodies see the same monomorphic member types. The checker unifies
results and solves the final arrow effects before generalizing the group
against its enclosing scope. Each later use can instantiate its own type.
For direct recursive calls the least effect contains the reachable operation
and callback rows. Divergence alone contributes no effect. `!pure` still
constrains the body on every path.

For example, the command prelude can declare the following signatures.

```text
operation IO::read_byte : unit -> Option Byte !{input,suspend,fail(ReadError)}
operation IO::write_byte : Byte -> unit !{output,suspend,fail(WriteError)}
operation IO::write_string : string -> unit !{output,suspend,fail(WriteError)}
```

The deterministic digit corpus can instead declare
`operation IO::write_i32 : i32 -> unit !{output}`. The profile selects
the available operation signatures and implementations. A declaration gives
the checker a type and effect row. It conveys no capability. `perform` takes
a declared operation and one argument. Declaring an operation that groups
multiple arguments into a pair requires a later type grammar. The first byte
operations each take one scalar or unit argument. Ordinary pair expressions
and higher-order functions over pairs remain available.
Ordinary bindings, including higher-order helpers, use application. Thus
`perform double 3` parses, then fails checking because `double` names a
function. These forms cover the M1 corpus without function annotations on every
definition. Full type annotations, general effect-row syntax
and handler grammar remain later work.

The five ordinary bootstrap declarations (`Pair::first`, `Pair::second`,
`Byte::of_i32`, `Byte::to_i32`, `Option::fold`) remain unchanged. Callers
can separately select up to four pinned collection declarations for
`List::map`, `List::fold`, `Map::get` and `Map::update` through
`analyze_with_pinned`. They are source/prelude declarations with
caller-supplied revision-qualified origins, not extra ordinary slots,
module imports or runtime authority. Their schemes and observation
contract are in [source analysis](source-analysis.md#pinned-collection-declarations).
`Prelude` also carries explicit `OperationDeclaration` contracts; a contract
is valid only when its revision and declaration-name span match the selected
prelude declaration and its kind matches the expected signature and effect
row. Perform lowering maps primitives only by the exact resolved
`OperationId` and validated contract, never by spelling or signature alone.
Ordinary bootstrap primitives are likewise recognized by resolved binding
identity; direct calls and used alias chains are supported while standalone
ordinary values or unused aliases are rejected at the IR boundary.
`Analysis::collection` and `Checked::collection` expose partial and saturated
pinned collection calls with exact argument/invocation joins, callback
schemas targeting `Literal`, `Reference` and `Unsupported`, and compact
indexed static effect sites with exact checker join prefixes validated for
source, span, result and owner identity. Callback target, definition and
capture metadata are precomputed once and charged; collection observation
uses a bounded lookup over ordered entries. The checked IR builder lowers
saturated `List::map`/`List::fold` with supported closed callbacks into the
shared plan; `Map::get`/`Map::update` and unsupported callback targets remain
`Unsupported`.

## Operand order (#866)

Evaluate the callee first. For each argument from left to right, evaluate the
argument once and apply the current function to its value before evaluating the
next argument. Evaluate arithmetic operands and pair fields from left to right.
An escaping failure skips subsequent evaluation.

In `m1/operand-order.glia`, evaluating the callee writes `1`. Its first
argument writes `2`, application writes `3`, and the next argument writes `4`.
The fixture expects `1234`. Existing `m1/map-output.glia` sequences callback
calls with bindings, and `m1/partial.glia` already requires once-only argument
evaluation and repeated body effects. Both keep their original observations.

## Stdin lowering

[#866](https://github.com/wetware/ww/issues/866) must lower `IO::read_byte`
through the [shared input reader](command-contract.md#shared-input-reader).
[#1012](https://github.com/wetware/ww/issues/1012) owns the source range API
and lowering evidence. All helpers and library calls must use the same
cursor for the command. Each invocation resets that shared cursor once at
wrapper entry before root initializers whenever a read is reachable, so a
reused instance starts from fresh input; initializers and the entry then share
it until return. Keep the bounded refill area separate from live application
payloads and adapter scratch. Preserve the cursor and unread bytes across
suspension. Keep decoding and parser lookahead in the caller.

When the buffer is empty, a byte read refills once through
[ABI v2 `read(ptr, len)`](core-abi.md#stdin) with positive capacity.
Return successive `Some b` values from the confirmed prefix. Map 0 to
`None` and −1 to a catchable `ReadError` at the requesting source operation.
Preserve handler boundaries. A nonempty range with no buffered suffix can
read directly into a linear destination. Return short reads immediately.

A WasmGC array has no linear address. Root the destination across suspension,
reserve bounded linear staging and copy only the confirmed prefix into the
array. Account for the live array, staging space and copy cost. Handwritten
core fixtures exercise the ABI. Frontend and standard library acceptance
still require generated code and source-level checks.

## Stdout lowering

The frontend and standard library must expose explicit contiguous output
operations. Lower a contiguous linear byte range to one
[ABI v2 `write(ptr, len)`](core-abi.md#stdout). The caller supplies any text
encoding. [#1012](https://github.com/wetware/ww/issues/1012) owns the source
API and lowering evidence, including staging for values without a linear
address. Names, signatures and buffer representation remain open.

The [command extension](core-emission.md#string-literal-output) supports
`perform IO::write_string "Hello, World!\n"`. Each operation writes exactly
the decoded bytes. No delimiter or newline is implicit. An empty literal
still issues one valid empty range. Preserve each `WriteError` at its
originating operation. Evaluate the argument once before writing. A
local immutable string can be bound, aliased and reused in its scope.
Keep all initializer effects, including those of discarded bindings.
String-valued calls, local functions and top-level or lexical captures use
the shared string/function lowering in [managed values](managed-values.md).

Evaluate each `IO::write_byte` argument once. Store its octet in application
memory and issue one length-one write. Prove the `Byte` invariant or check
the range before narrowing. Keep the payload stable through suspension.
Each call can raise `WriteError` at its own source location. Preserve
evaluation order and handler boundaries. Never combine independent writes
or retry a failed write implicitly.

The [Cell experiment](../../tests/glia/bulk/README.md) counted 4,096 streams
for 4,096 length-one calls, with timing close to scalar v1. One explicit
4,096-byte write used one stream. A byte loop therefore does not satisfy
the contiguous output requirement.

## Interactive submission

For the extended shell and browser, submit one expression (including a
local binding) or a nonempty sequence of declarations. Use the
[extended syntax](language-design.md#declarations-and-arrow-effects).
Consume and check the whole buffer tentatively before any evaluation.
Never run just a valid prefix, split on newlines or invoke `main` merely
because the buffer defines it.
No source terminator is required. The first-command `phrase` production
above remains unchanged.

Show the current editing mode and how to submit. Where the client can
distinguish paste from typing, start each draft in single-line mode.

| Action | Behavior |
|---|---|
| Enter on a complete single line | Submit once. To extend a complete prefix, use Newline first. |
| Enter on incomplete single-line input | Insert a newline with continuation indentation and enter multiline mode. |
| Enter on invalid single-line input | Keep the draft and report the first definite error. |
| Explicit Newline | Insert a newline with continuation indentation and enter multiline mode, even at a complete prefix. |
| Enter in multiline mode | Insert a newline with continuation indentation, even after edits leave one complete line. |
| Paste or recall history | Insert editable text without dispatch and enter multiline mode. |
| Explicit Submit | Submit the entire draft. Keep invalid or incomplete text editable. Blank or comment-only input has no effect. |
| Cancel while editing | Discard the draft and keep the session alive. |
| EOF | Never submit residual input. Distinguish deletion in a draft, EOF at an empty prompt and transport closure. |

An open delimiter, unfinished literal, missing operand, incomplete arm or
signature awaiting a definition can require continuation. Prefer an earlier
incompatible token over an incomplete suffix. Reconsider an unfinished
brace when `case`, a same-depth `with` or the matching close settles its role.
Recovery can improve diagnostics but cannot initiate evaluation.

Without reliable paste framing, require explicit submission from the outset
and after each reset. Read sizes and delays cannot identify paste. Keep
history and prompt input separate from program streams. Qualify terminal
mode restoration, interrupt handling and bracketed paste in the client.
Do not assume terminals distinguish modified Enter keys. Separate actions
such as Escape then `n` or `s` are candidate bindings. In a browser, expose
explicit actions and suppress repeated or composition-related submission.

## Persistent typed environment (#866/#871)

The [source checker](../../glia/frontend/src/analysis/session.rs) accepts one
parsed definition or expression per submission. It lends inferred types,
effects and binding identities to the admission callback. A future checked IR
consumer must retain resolved bindings, captures, calls, declared operations
and revision-qualified source sites before returning.

Keep one `glia_frontend::analysis::session::Session<V>` per shell session.
Use `Session::default()` and pass the same submission's `parsed()` and
`ticket().revision()` to `prepare`, followed by the remaining work allowance
and admission callback. Keep the immutable source with the submission.
The checker borrows the parsed owner, including its arena, without parsing
again. The caller must enforce ticket ownership. Revision numbers increase
within that session and remain consumed after rejection or cancellation.
An exact-budget retry needs a fresh revision.

A type submission publishes its complete group through
`Evaluation::publish_types`. Dropping the evaluation discards the group.
Checking selects the latest published constructor by name. Earlier values
keep their original nominal identities. This API supports frontend admission
tests independently of scalar shell execution.

The command and phrase paths share declaration checking, expression tasks
and scheme replay. A phrase needs no entry point. Its `main` is ordinary.
The initial session profile selects no external declarations or operations.
The graph retains all binary joins because later prompts can add constraints.
Only quantified type and effect variables freshen at use. A partial application
keeps its weak identities through aliases and captured references.

The session owns evaluated values, closure environments and live capability or
process handles. Checked IR refers to bindings by identity. A successful
binding records its evaluated value once. Using that binding again reuses the
same value, including any process identity. Closing a session releases its
owned handles through the ordinary lifecycle. Checking a phrase runs no effects.

**Atomic phrase checking.** Check against tentative bindings and constraints.
If checking fails, discard all tentative bindings and refinements, including
changes to existing monomorphic type and effect variables. Return a source
diagnostic. Preserve all refinements committed by prior successful phrases.

**Admission and evaluation (#871).** The frontend's internal
`Transaction::prepare` validates the batch once. It lends admission a
read-only graph and the remaining work allowance. Admission must produce
owned evidence on rejection and reserve the resources needed to publish
on success. Rejection, abandonment or cancellation before start drops the
transaction and restores the graph. Spent work stays charged.

The session must keep the submission alive through admission and recheck
its ticket and cancellation before consuming `Prepared::begin_evaluation`.
This infallible transition commits shared type and effect refinements and
returns the admitted output. Keep those refinements after interruption or
evaluation failure because a value may have escaped. Never replay effects.
Publish a new name and value together only on successful evaluation.
Graph membership alone does not make a binding visible.

**Algebraic functions.** In `phrase::plan_algebraic`, a named unary
parameter and result can have different ground types. The admitted types
are unit, Boolean, i32, tuples and nominal applications of admitted types.
The planner checks nested arguments without unfolding recursive families.
Unresolved type variables and function-valued arguments or results remain
unsupported. The scalar phrase profile still requires i32 arguments and
results. For retained producer bodies, include `TypeTable::retained_bytes`
alongside the other owned block vectors.

**Algebraic comparison.** For an admitted `Kind::Equal`, resolve the operand
type in the owning block. Translate nominal identities and ordered arguments
to session descriptors before using `phrase::equality::Equality`. Supply
sealed roots and charge the shared work allowance on each `step`. The caller
bounds the pair table with `scratch_bytes` and reserves room for two roots
per stored pair plus two current roots. Check cancellation between batches.
Dropping the comparison releases its roots. Only `ControlFlow::Break` carries
a Boolean. Report work, scratch, allocation and storage errors at the
operation origin. These rules also apply to `!=`.

**Observation and publication.** The callback receives `&Checked<V>` and
the remaining work counter. `binding` and `fact` describe this submission.
`published` checks the full ID of an earlier binding and returns its name,
formal identities and opaque value handle. `Graph::initializer` supplies the
original judgment, binder origin and immediate alias target. Use the
instance ID on each reference to inspect the specific use. The callback
must copy data needed after admission. Neither the syntax nor temporary
fact tables become session storage.

`Rejected::Check` carries a checker failure, including resource exhaustion.
`Rejected::Admission` carries the consumer's rejection. On success
`begin_evaluation` returns the admitted output and an exclusive
`Evaluation`. Call `publish(value)` only when a named initializer succeeds.
It installs both reserved slots without allocation. Drop the evaluation on
failure or interruption. Expressions and discarded definitions publish
nothing. A forgotten guard blocks further preparation in that session.

**Current names.** Resolve parameters and local definitions before entering
the published scope. Verify its head by full binding ID. Try the newest
publication first. The session keeps up to 64 directory positions sorted
by spelling length and then by exact bytes. Each position points to the
latest publication of one of the first 64 distinct spellings. Directory
positions skip locals and failed evaluations. Read the full graph ID
from the selected entry.

A new spelling fills a free slot. A shadow replaces the position for
an indexed spelling, even when full. No spelling is evicted. Before
saturation, a miss proves absence. At saturation, a miss resumes the
reverse lexical walk after the newest entry. Repeated fallback can still
cost quadratic cumulative work. Earlier closures, aliases and published
value lookups continue to use their original full IDs.

**Recursive publication.** The scalar shell admits named `i32 -> i32`
members, including integer comparisons in conditionals. It stages the
whole group before publishing any name. A rejected or cancelled group
leaves prior names and function bodies available. Later shadowing does
not change calls between previously published members. The evaluator
replaces a frame on a tail call after evaluating its argument. Ordinary
calls consume frame slots. Both paths charge fuel and poll for cancellation.

**Charging and rollback.** Charge one unit per visited lexical link, one
per index search, one per probe and the spelling length for each equal-length
comparison. Plan the update before admission. Charge 64 units to initialize
the first publication, one per shifted position and one for the final
position write. These charges survive rejection or cancellation. The
exclusive guard keeps the plan valid. Only successful value publication
applies it. The inline index needs no heap allocation.

**Bounds.** The directory keeps shadowed entries for earlier uses. Its aggregate
budget of `MAX_NAME_BYTES` (one source buffer) covers published spellings
and the source spans of retained type declarations. Graph limits bound
the number of definitions and formal parameters. The caller budgets
runtime payloads, IR and source history separately. Graph allocations can
grow after expression checks and failed evaluations. Rollback restores
logical contents and can leave reusable vector capacity. Closing the
session releases these allocations.

**Native session measurements ([#1226](https://github.com/wetware/ww/issues/1226)).**
Checking and publishing `let x = 21` and `let double x = x * 2`, then checking
`double x`, cost 185 work units with the index and 114 with the reverse walk.
After those two definitions, 2,046 submissions of `let x = double x` cost
112,527 units with the index and 2,190,240 with the walk. Publishing 2,046
distinct ascending names instead cost 148,423 and 36,828 units respectively.
The index added 272 inline bytes to `Session<u32>` on arm64 macOS.

The native scalar evaluator at `5ff9afeb` reached the same limits with both
lookup strategies. After the two definitions, 4,094 short expressions or
fuel failures fit before the start limit. Retained code filled after 2,046
additional small definitions. Expressions with six nested calls reached
`RowLimit` after 3,449 successes. The session remained usable after 4,096
rejections or pre-start cancellations. These limits depend on the workload.
Graph reclamation remains deferred. Even a failed evaluation can leave
committed refinements reachable from an earlier binding.

The command frontend still uses `commit` with no additional admission work.
Installed execution and the production phrase IR adapter remain separate.

In `later/session-partial.glia`, one phrase fixes a partial application at
unit. The next phrase rejects its i32 use. In `later/session-check-failure.glia`,
a rejected phrase tries both types. The next phrase successfully fixes the same
previously unconstrained parameter at a pair. Run both cases against the first
real checked IR.

## Later typed WAT helpers (#963)

A checked IR node could carry typed operands, results, verified instructions,
effects and source spans. Evaluate operands once in the ratified order. Check
the helper's effects and trap behavior before lowering through the ordinary
ABI. For example, raw signed division would need adaptation for typed
zero-divisor failure and wrapping `min_int / -1`. Helper syntax, instruction
admission and representation remain open. [Issue #963](https://github.com/wetware/ww/issues/963)
owns qualification after the frontend exists.

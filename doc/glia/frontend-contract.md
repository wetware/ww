# First frontend and persistent phrase checking

[The language specification](README.md) defines HM inference, transitive effect
inference and the conservative value restriction. The candidate decisions below
need maintainer ratification. The `proposed/` [fixtures](../../tests/glia/conformance/README.md)
record their observable consequences.

## Candidate first grammar (#866)

Use the existing ML fixtures as the parser's first input language. This EBNF
uses braces for repetition and brackets for optional text. The parser consumes
a complete file, prelude or interactive phrase.

```ebnf
file       = { definition }
phrase     = definition | expr
definition = "let" binder [ parameter { parameter } [ "!pure" ] ] "=" expr
binder     = identifier | "_"
parameter  = binder | "(" ")"
expr       = definition "in" expr | "func" parameter { parameter } "->" expr | sum
sum        = product { ("+" | "-") product }
product    = unary { "*" unary }
unary      = "-" unary | apply
apply      = ( atom | "perform" name atom ) { atom }
atom       = name | decimal | "(" [ expr [ "," expr ] ] ")"
name       = identifier [ "::" identifier ]

prelude    = { "operation" name ":" type "->" type "!" "{" effects "}" }
type       = [ "Option" ] identifier
effects    = [ effect { "," effect } ]
effect     = identifier [ "(" identifier ")" ]
```

Identifiers match `[A-Za-z][A-Za-z0-9_]*`. Reserve `let`, `in`, `func`,
`perform` and `operation`. Recognize `!pure` as one token. In a type,
`Option` requires one type argument.
`decimal` contains one or more ASCII digits. Whitespace, including newline,
separates tokens where needed. A new top-level `let` starts the next
definition. A local `let` requires `in`. `_` discards a value.
Arithmetic operators in each repetition associate to the left. Parse
`f - 1` as subtraction and `f (-1)` as application. Accept signed decimal
i32 constants including `-2147483648`; diagnose out-of-range literals.
Addition, subtraction, multiplication and unary negation wrap modulo 2³².

Group parameters by juxtaposition. `let f x y = body` invokes `body` when
the second argument arrives. Allow `!pure` after the last parameter to pin
the body effects. Without the annotation the checker infers the row, including callback
effects. Generalize eligible explicit-argument definitions and function values.
Keep a bound partial application monomorphic even when constructing it is pure.
The command entry is `let main () = ...` with unit body result.

For example, the command prelude can declare the following signatures.

```text
operation IO::read_byte : unit -> Option Byte !{input,suspend,fail(ReadError)}
operation IO::write_byte : Byte -> unit !{output,suspend,fail(WriteError)}
```

The deterministic digit corpus can instead declare
`operation IO::write_i32 : i32 -> unit !{output}`. The profile selects
the available operation signatures and implementations. A declaration gives
the checker a type and effect row. It conveys no capability. `perform` takes
a declared operation and one argument. Use a pair for a compound argument.
Ordinary bindings, including higher-order helpers, use application. Thus
`perform double 3` parses, then fails checking because `double` names a
function. These forms cover the M1 corpus without function annotations on every
definition. Full type annotations, general effect-row syntax, pattern matching
and handler grammar remain later work.

## Candidate operand order (#866)

Evaluate the callee first. For each argument from left to right, evaluate the
argument once and apply the current function to its value before evaluating the
next argument. Evaluate arithmetic operands and pair fields from left to right.
A failure skips the remaining siblings. This gives effects and failures a
reproducible order across compiler generations. Leaving the order unspecified
would permit more reorderings but require explicit bindings to predict the
bytes from effectful siblings.

In `proposed/operand-order.glia`, evaluating the callee writes `1`. Its first
argument writes `2`, application writes `3`, and the next argument writes `4`.
The candidate expects `1234`. Existing `m1/map-output.glia` sequences callback
calls with bindings, and `m1/partial.glia` already requires once-only argument
evaluation and repeated body effects. Both keep their original observations.

## Persistent typed environment (#866/#871)

The frontend accepts a phrase plus a session's current typed environment.
On success it returns checked IR, the inferred type and effects, and proposed
changes to bindings and constraints. The IR identifies resolved bindings,
captured variables, calls and declared operations, with source spans for
diagnostics. An environment entry distinguishes quantified variables from
shared monomorphic type and effect variables. Freshen only quantified variables
at use. The next prompt must see constraints fixed by prior successful phrases.

The session owns evaluated values, closure environments and live capability or
process handles. Checked IR refers to bindings by identity. A successful
binding records its evaluated value once. Using that binding again reuses the
same value, including any process identity. Closing a session releases its
owned handles through the ordinary lifecycle. Checking a phrase runs no effects.

**Candidate failed-check rule.** Check against tentative bindings and
constraints. If checking fails, discard all changes, including unifications
of existing monomorphic variables, and return a source diagnostic. Retaining
such a unification would let a rejected phrase change the type of an existing
binding. A successful phrase commits its bindings and refinements. If evaluation
fails after checking succeeds, preserve earlier bindings and external effects.
The policy for refinements needed by values that escaped during evaluation
requires separate adjudication with #871.

The intended `later/session-partial.glia` case fixes a partial application
at unit and rejects its i32 use at the next prompt. In the candidate
`proposed/session-check-failure.glia`, a rejected phrase tries both types,
then the next phrase successfully fixes the same previously unconstrained
parameter at a pair. Run both against the first real checked IR. The contract
does not select an evaluator, shell protocol or serialized IR.

## Later typed WAT helpers (#963)

A checked IR node could carry typed operands, results, verified instructions,
effects and source spans. Evaluate operands once in the ratified order. Check
the helper's effects and trap behavior before lowering through the ordinary
ABI. For example, raw signed division would need adaptation for typed
zero-divisor failure and wrapping `min_int / -1`. Helper syntax, instruction
admission and representation remain open. [Issue #963](https://github.com/wetware/ww/issues/963)
owns qualification after the frontend exists.

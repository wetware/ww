# Glia language design record

A programmer can discover a computation in the shell, give it a name and use it
unchanged in a command under the same profile, library snapshot and grants.
OCaml is the reference for familiar behavior. When diverging, record the
problem solved and a production precedent where one exists.

Read this record alongside the [language semantics](README.md) and
[decision log](decisions.md). The [first-command grammar](frontend-contract.md),
[command contract](command-contract.md) and [ABI v2](core-abi.md) continue to
govern the bootstrap profile. A target spelling does not enable a feature in
that profile. Use the [corpus](../../tests/glia/conformance/README.md) for
observable expectations and check support separately for each execution path.

| Status | Meaning |
|---|---|
| Ratified semantics | Preserve this behavior as the feature enters a profile. |
| Ratified surface | Use these conventions for new examples in the extended language. |
| Proposed clarification | Review the concrete choice and counterexample before relying on it. |
| Research | Evidence or a separate design decision is still needed. |

## Ratified semantics

### Evaluation, generalization and products

- Evaluate a binding once. References share the resulting value. Evaluate the
  callee, evaluate one argument, invoke that stage, then continue with the
  next argument. Evaluate arithmetic operands and pair fields left to right.
  An escaping failure skips subsequent work. This explicit order makes an
  effectful program predictable in the shell and in generated code.
- A grouped definition delays its body until its final parameter. Supplied
  arguments of a partial application have already run. A returned function
  has a separate invocation. Preserve source identities and individual effect
  occurrences even when multiple occurrences have the same label.
- Generalize eligible explicit functions and function literals. Direct aliases
  preserve the original scheme or monomorphic sharing. A bound partial
  application stays monomorphic even when constructing it is pure. A pipe or
  annotation cannot manufacture generality.
- Pairs have independent component types. Sharing between components is
  possible, never compulsory. Projecting a function preserves its latent
  effects without invoking it. Mapping one callback over both fields happens
  to constrain their types to agree.
- A `let` pattern must be irrefutable. Accept `let (x, y) = p` for a pair.
  Reject `let Some x = lookup k`. Require exhaustive matching over closed
  alternatives, with an explicit wildcard when desired. Match nested patterns
  locally. Matching never fetches a block or calls a remote service.

### Effects, failures and authority

A signature can pin the effects of an individual arrow. Repeating an effect
variable connects the corresponding rows. The annotation on the final
parameter of a grouped definition constrains body evaluation. It leaves caller
argument effects and the bodies of returned functions independent. `!pure`
requires empty residual effects and permits divergence.

| Situation | Outcome |
|---|---|
| A key is absent in available data | An ordinary optional value such as `None`. |
| A required shared block is unavailable | A typed resolution failure, distinct from absence. |
| An application wants to inspect the outcome | `attempt (lookup k)` produces a result value. |
| A trap, resource limit or host cancellation interrupts execution | A separate runtime outcome. The typed failure handler cannot turn it into success. |

Failure alternatives compose and stay visible until handled. `attempt` scopes
evaluation, including failure received after suspension. It removes the
handled failure alternatives only. Resolution, RPC, suspension, output and
state effects remain. A signature allowing only resolution still requires
handling any possible failure. Completed writes persist. Recovery and retries
are application choices.

For a sequential traversal, compare these illustrative calls.

```glia
attempt (List::map lookup keys)
List::map (func key -> attempt (lookup key)) keys
```

The first stops on the first escaping lookup failure. The second can return
one outcome per key. A result combinator consumes an existing value. A pipe
evaluates its input before the stage can catch anything. Put the fallible
expression inside the recovery scope.

Imports and operation declarations confer no authority. Pass granted handles
as values, including explicitly supplied input and output. Ordinary library
calls can use `perform` internally. The nearest active handler interprets an
operation. A local interpretation may discharge it. Work performed by the
handler contributes its own effects. Private state reads and writes are
non-suspending effects.

A suspended request retains its own handlers and lexical captures. A second
request can enter the same object during genuine suspension. Resume each
continuation at most once. Preserve delivery order from one sender on the
same reference where supported by the transport. Completion order may differ.
Permit a dependent send on a promised capability before `await` needs the
answer. These are service semantics under [#873](https://github.com/wetware/ww/issues/873).

### Data and sessions

- Typed signed i32 addition, subtraction, multiplication and negation wrap.
  Division truncates toward zero. The minimum integer divided by −1 wraps
  to itself. Zero divisors cause typed failure. Checked operations surface
  overflow explicitly.
- Check structural equality eligibility statically. Reject unsupported
  comparisons, including functions and capabilities nested in products.
  Immutable resident maps share structure and have pure lookup. Materializing
  shared data can fail. The resulting resident data needs no resolver.
- Text is valid UTF-8. Bytes cover all octets. Normalize identifiers to NFC
  for lookup and duplicate checking, retaining original byte spans. Leave
  string contents and binary data unchanged.
- Prefer data-last functions. Use one advancing cursor for aliases of a live
  view, sharing pending transformed output as well as input position. Immutable
  data supports fresh traversals. Preserve callback timing, bounded demand,
  failure boundaries and confirmed progress. Never automatically repeat a
  write with uncertain progress. See [incremental I/O](README.md#pipelines-and-incremental-io).
- The shell retains evaluated bindings, including the identity of processes,
  capabilities and closures. Rejecting a phrase discards tentative type and
  effect refinements. Inspection and completion must not evaluate user code.
  Keep prompt input separate from program input. Preserve committed external
  effects across runtime failure. Hard cancellation of the owner may end the
  session. The [session contract](frontend-contract.md) distinguishes check
  rejection from evaluation failure.

## Ratified surface

Examples below illustrate the target surface. Library names and type names
used for illustration remain subject to the [inventory](https://github.com/wetware/ww/issues/1101).

```glia
let errors input =
  input
  | Text::lines
  | Stream::filter (String::contains "error")

let classify result =
  match result {
    case Ok (Some value) -> value
    case Ok None -> 0
    case Error _ -> -1
  }
```

Use a single forward bar, following UNIX pipelines. Short pipelines stay
inline. Multiline stages start with the bar. `x | f a | g` evaluates `x`
once, constructs `f a`, invokes it with the saved value, then evaluates
and invokes `g`. Preserve the [precedence and effect rules](README.md#forward-application).

Every match encloses its cases in braces. Indent each `case`. Use `->` for
arms and `func` bodies. Keep `let ... in`, `if ... then ... else` and
expression-valued branches. Use `rec` for explicit recursion and reserve
`and` for groups. Use `=` for binding, `==` for equality, `!` for negation,
and short-circuit `&&` and `||`. Keep `::` for module qualification and
`.` for field access.

```glia
map : ('a -> 'b !e) -> list<'a> -> list<'b> !e
```

Infer by default. Allow separate curried signatures and local annotations
such as `let increment (x: i32) = x + 1`.
Use apostrophes for type variables and angle brackets for generic arguments.
The separate signature for `map` is schematic. It shares the callback's effects with the final invocation.
Use parentheses to delimit an arrow used as an argument or returned value.

```glia
pub record peer {
  name string
  port i32
}

let alice = Peer{name: "alice", port: 8080}
let bob = { alice with name: "Bob" }
let ports = {"http": 80, "https": 443}

pub type color {
  Red
  Green
  Blue
}

pub type opaque port { Port i32 }
alias count = i32
```

- A `record` declares a fixed set of fields. Supply every field, with punning
  where the variable and field agree. Functional update keeps the original
  value intact. Maps accept key expressions, including quoted string keys.
  Use `[x, ..rest]` in list construction and patterns, following Gleam.
- A `type` introduces a distinct algebraic type. An `alias` is transparent.
  Use a single-constructor type and an exported validating function for an
  invariant such as a valid port. Capitalize modules and constructors, including
  record constructors. Use lowercase names for ordinary values and types.
- Declarations are private by default. `pub type` exposes all constructors,
  `pub record` all fields. `pub type opaque` and `pub record opaque` expose
  the type while keeping representation operations inside its defining module.
  Outside code cannot construct, destructure, read or update hidden representation
  directly. Visibility applies to the whole representation.
- A module can span files. Allow dependencies across those files. Restrict
  ordinary library initialization to pure computations initially. Keep command
  initializer order unchanged. The compiler and shell resolve the same
  authenticated source snapshot for a given profile.
- Use explicit numeric base prefixes. Leading zeroes never imply octal.
  Use `f"..."` for interpolation. Use zero-based half-open slices with
  omitted endpoints at the natural boundaries, as in `bytes[2:]`.
- Give `ww glia fmt` one canonical style. Omit a trailing comma in formatted
  sequences. Keep leading pipes and visibly indented cases. Flatten nested
  matches only with proof that scope, coverage, evaluation order, diagnostics
  and effects survive. Preserve comments. Leave uncertain cases alone.

## Proposed clarifications

These choices are ready for review. Each has a small distinguishing test.
They leave first-command source and the current solver untouched.

### Parsing and formatting

| Source | Proposed reading |
|---|---|
| `f[0]` and `f [0]` | Index versus application to a list. A postfix bracket must touch its receiver. |
| `f x[0]` and `(f x)[0]` | Pass an indexed value versus index the result of a call. |
| `Peer{name: x}` and `Some {"k": x}` | Adjacent capitalized constructor opens a record. A separated map is an argument. |
| `match None { case None -> 0 case Some x -> x }` | The brace followed by a first `case` opens arms, even after a constructor. Parsing and exhaustiveness are separate checks. |
| `f"x"` and `f "x"` | Interpolation versus ordinary application. |
| `!pure` | In annotation position, the purity pin. In expression position, negate a value named `pure`. Preserve the bootstrap token in its profile. |
| `a \|\| b \| f` | Apply `f` to the short-circuit result. Require parentheses to compare the result of a pipeline. |

Reserve `case`. Classify the opening brace by its next significant token,
skipping comments. A match needs at least one arm. Reject a local collision
between a generated record constructor and another constructor. Diagnose
`Peer {name: x}` at the gap when `Peer` names a record constructor. Never
retry a different parse based on inferred types. Keep original byte offsets
across trivia, Unicode normalization and multiline editing.

Allow implicit field and constructor separators at complete declaration
boundaries. A newline before a pipe continues the expression. Indentation
does not determine scope. Preserve the parse when formatting, including
adjacency. Reparse and check idempotence. For structural simplification,
check binding identity and coverage separately from whitespace changes.

A reduced LALR(1) experiment used application by juxtaposition, postfix
indexing and slices, singleton and empty lists, map and record literals,
nested matches, Boolean operators, comparison, arithmetic and forward pipes.
With an adjacent record opener already distinguished, ordinary `[` and `{`
produced two bracket conflicts and one brace conflict. Splitting only the
postfix bracket left the brace conflict. Splitting only the case opener left
both bracket conflicts. Splitting both removed all three in that fragment.
For the full grammar, repeat these pairs in command and phrase contexts,
including comments, incomplete input, multiline continuations and malformed
arms. The fragment did not exercise declaration separators, the full lexer,
or the production parser. The [bootstrap parser](../../glia/frontend/src/grammar.lalrpop)
remains the reference for first-command input.

### Typing and initialization

- Keep exact numeric constants until a concrete type is required. At an
  ordinary arithmetic operator, use the expected or constrained operand
  type, defaulting unconstrained integer arithmetic to i32. Check literal
  representability including the signed minimum. Thus `2147483647 + 1` at
  i32 wraps to `-2147483648`, while `2147483648` alone fails at i32.
  Folding must agree with runtime evaluation. Reserve wider exact arithmetic
  for explicitly specified constant contexts. This limits the Go-inspired
  convenience to places where it preserves existing programs.
- Read a trailing effect on a curried result as belonging to its final
  arrow. Parenthesize returned arrows to distinguish construction from
  invocation. Infer omitted effects and expose the inferred rows in the
  checked interface. Keep `!pure` explicit when absence is contractual.
  Require a tested policy for public effect bounds before adding any
  weakening rule to exact row equality.
- Apply the irrefutability rule to parameters too. A single visible
  constructor with irrefutable fields qualifies. A hidden constructor
  cannot establish a pattern outside the defining module.
- Keep opaque equality unavailable by default. Allow an explicit public
  comparison function. This prevents a representation change from silently
  changing a client's equality. Keep implicit formatting from exposing
  private fields or invoking effectful user code.
- Resolve a module's declarations across its pinned files before ordering
  initialization. Check explicit recursive function groups together. Reject
  other dependency cycles with a source path for the cycle. Use dependency
  order, breaking independent ties by stable snapshot-relative path and
  declaration offset. Directory enumeration and fetch order must have no
  effect. Purity alone guarantees neither termination nor bounded cost.
  Check duplicate normalized names and permuted discovery order under
  [#1121](https://github.com/wetware/ww/issues/1121).

## Research and delivery

| Owner | Evidence still needed |
|---|---|
| [#870](https://github.com/wetware/ww/issues/870) | Preserve specific heterogeneous failures through composition and recovery. Decide selective recovery syntax, public bounds and the exact constant contexts with negative cases. Test direct self tail calls at depth with effects, resource accounting and cleanup before guaranteeing constant stack. |
| [#869](https://github.com/wetware/ww/issues/869) and [#1101](https://github.com/wetware/ww/issues/1101) | Measure persistent map candidates including CHAMP, escaping captures and immutable collection costs. Keep source algorithms independent of layout. |
| [#1012](https://github.com/wetware/ww/issues/1012), [#1136](https://github.com/wetware/ww/issues/1136) and [#1137](https://github.com/wetware/ww/issues/1137) | Qualify bytes, builder ownership, suspended traversal, bounds failures, indexing units, text boundaries and buffering before publishing APIs. |
| [#871](https://github.com/wetware/ww/issues/871) and [#1096](https://github.com/wetware/ww/issues/1096) | Compare retained IR values and resident compiled environments with effectful initialization, rejection, interruption and cleanup. Decide post-check failure policy. |
| [#1135](https://github.com/wetware/ww/issues/1135) | Replay input, stage construction, invocation and failure in distinct traces. Include grammar and formatter boundaries above as the forms become available. |

R3 requires the installed compiler, [local source execution](https://github.com/wetware/ww/issues/1141),
persistent shell and a usable source library with [authenticated distribution](https://github.com/wetware/ww/issues/1120)
and pinned imports. Preserve all five bootstrap entries and distinct compile
and execute grants. Choose the supported subset through the inventory.
Pipelines follow the first command independently. The UNIX examples and the
downloader are design probes. They add no release gates. Self-hosting and
full service authoring remain later work.

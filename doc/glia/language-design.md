# Glia language design record

A programmer can discover a computation in the shell, give it a name and use it
unchanged in a command under the same profile, effective FHS library and grants.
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
| R3 library | Provide these facilities in R3. Example names remain subject to the library inventory. |
| Implementation direction | Prefer this approach for qualification. Keep representation details private. |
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

Typed failures propagate automatically and remain visible until handled.
`attempt (e)` converts success or a typed failure during evaluation of `e`
to a result. Preserve failure identity and payload. The scope includes
resumption after suspension but excludes a later invocation of a returned
function. For selective recovery, match exhaustively and explicitly
propagate unhandled alternatives. Keep resolution, RPC, suspension, output
and state effects. A resolution-only signature still requires handling
possible failures. Completed writes persist. Never retry uncertain effects
automatically.

Initially support recovery over a closed set of alternatives with a
provable residual row. Preserve ordinary forwarding of unknown effects.
General subtraction from open rows remains unqualified.

Infer exact effects per arrow. Preserve the exact scheme on import from
each module. A public declaration can specify a separate
effect ceiling. Check the bound without narrowing the inferred scheme.
The implementation must accept every promised callback input and stay
within the bound for every possible outcome. Initially check ceilings on producer
stages with closed effect rows. Keep exact row equality and explicit purity requirements. Recheck
clients on upgrade. Adding a failure within an existing ceiling can
invalidate an exhaustive match. A ceiling does not replace the exact scheme
visible to clients or weaken the [row equations](effects.md).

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

- Keep integer literal magnitudes exact through contextual range checking.
  Only the directly applied innermost minus can admit the signed minimum.
  Default unconstrained integer literals and ordinary integer arithmetic to
  i32 before generalization or publication. Require explicit conversions
  between typed values. Type each operation before folding it. Preserve
  evaluation order and failure sites. At i32, `(2147483647 + 1) / 2` yields
  `-1073741824`. Reject `2147483648 - 1` at the first literal in that type.
  Preserve bootstrap conversion behavior. For example, `Byte::of_i32`
  returns an option. Keep this bootstrap binding during migration.
  The new exact `from_i32` conversion to `u8` raises `Overflow` outside
  0 through 255. An explicitly wrapping conversion retains the low eight bits.
- Use fixed-width `u8`, `i32`, `u32`, `i64` and `u64`. The name `Byte`
  aliases `u8`, including in composite types and generic arguments.
  Both spellings share arithmetic, equality, hashing and conversions.
  Integer addition, subtraction, multiplication and signed negation wrap
  at the selected width. Division truncates toward zero. The minimum signed
  integer divided by −1 wraps to itself with remainder zero. Integer division
  and remainder by zero cause typed failure. Checked operations report
  overflow. Warn about statically detectable accidental overflow without
  changing the result or warning on explicit wrapping operations.
- Check structural equality eligibility statically. Reject unsupported
  comparisons, including functions and capabilities nested in products.
- Text is valid UTF-8. Bytes cover all octets. Normalize identifiers to NFC
  for lookup and duplicate checking, retaining original byte spans. Leave
  string contents and binary data unchanged.
- Default general-purpose whitespace splitting to Unicode `White_Space`
  from the Unicode version pinned by the compatibility profile. Keep explicit
  ASCII splitting. The [text contract](README.md#whitespace-splitting) records
  the separate ASCII `wc` control and the candidate record policy.
- Prefer data-last functions. Use one advancing cursor for aliases of a live
  view, sharing pending transformed output as well as input position. Immutable
  data supports fresh traversals. Preserve callback timing, bounded demand,
  failure boundaries and confirmed progress. Never automatically repeat a
  write with uncertain progress. See [incremental I/O](README.md#pipelines-and-incremental-io).
- The shell retains evaluated bindings, including the identity of processes,
  capabilities and closures. Rejecting a phrase discards tentative type and
  effect refinements. Inspection and completion must not evaluate user code.
  Keep prompt input separate from program input. Preserve committed external
  effects across runtime failure. Hard cancellation of the owner ends the
  session. The [session contract](frontend-contract.md) distinguishes check
  rejection from evaluation failure.

### Floating-point numbers

Use IEEE 754 binary32 for `f32` and binary64 for `f64`. Default an
unconstrained floating-point literal to `f64`. Evaluate each operation at
its selected width, including during constant folding. Preserve signed
zeros, signed infinities and NaN results. Ordinary floating-point division
has no typed failure. For example, `1.0 / -0.0` yields negative infinity
and `0.0 / 0.0` yields NaN. Provide explicit checked arithmetic and the
predicates `is_nan`, `is_finite` and `is_infinite`.

Canonicalize NaN results of arithmetic deterministically across execution
targets. Preserve supplied bits on copy, storage and retrieval. Structural
equality treats all NaNs of the same type as equal and both zeros as equal.
Explicit IEEE equality compares every NaN unequal to itself and both zeros
equal. Apply structural equality recursively in eligible aggregates.

Both floating-point types qualify for structural hashing and map keys.
Within each type, use one hash input for all NaNs and one for both zeros.
Keep normalization local to comparison and hashing. A map constructed with
`-0.0` as its sole key accepts a lookup by `0.0` and enumerates `-0.0`.
An equal map constructed with `0.0` enumerates `0.0`. Taking reciprocals
of those keys distinguishes the maps' stored representations.

Replacing an equal key stores the latest supplied key representation even
when the associated value is unchanged. Earlier maps retain their own keys.
The following cases each start with one entry. Lookup by either key finds
the replacement at the same logical position in the new map.

| Original key | Supplied key | Earlier map enumerates | New map enumerates |
|---|---|---|---|
| `-0.0` | `0.0` | `-0.0` | `0.0` |
| `0.0` | `-0.0` | `0.0` | `-0.0` |
| `f32` NaN bits `0x7fc00001` | `0xffc00002` | `0x7fc00001` | `0xffc00002` |
| `f64` NaN bits `0x7ff8000000000001` | `0xfff8000000000002` | `0x7ff8000000000001` | `0xfff8000000000002` |

### Persistent collections

A resident map supports pure lookup. Use explicit authority for fallible
`SharedMap` resolution. Preserve the [lifetime and materialization
boundary](README.md#maps-and-lifetime). Traversing the resident structure
requires no resolver. A callback can have its own effects.

For a given key domain and compatibility profile, identical key sets yield
the same traversal sequence of structural equivalence classes on every
supported host. Enumeration returns the stored representatives. Insertion, deletion,
reinsertion, replacement, associated values and physical layout cannot
affect that sequence. Changing observable order is a compatibility decision.
Request a particular sort explicitly. Canonical durable encoding is independent
of both traversal and memory layout.

String keys compare for equality by their original UTF-8 bytes. For example,
U+00E9 and U+0065 followed by U+0301 are distinct keys. For equality-eligible
values, maps are equal exactly when their domains match and corresponding
values are equal. Check nested eligibility statically and respect opaque
boundaries. Hash collisions cannot establish equality. Different roots can
represent equal contents.

### Discard diagnostics

The [general warning for discarded pure expressions](https://github.com/wetware/ww/issues/1080)
excludes function values. For a discarded function value, warn by default
only when an application provably supplies too few arguments to reach its
grouped body. Allow suppression. Keep broader discarded-function warnings
opt-in, even when the expression is pure. Preserve argument effects. Never
automatically invoke the function, delete the expression or change spacing.

## R3 library

R3 prioritizes the language, compiler, interactive shell and a small,
coherent standard library. The standard library is an ordinary directory in
the Wetware FHS. Ship readable `.glia` source there alongside the compatible
tools. Ordinary FHS lookup, content identity, composition, retention and
lifecycle semantics apply. A standalone command needs no project manifest,
package installation or network lookup to use the installed library.

The effective standard-library directory CID identifies the selected library.
Standard-library overlays are an intended feature. The compiler and shell
naturally see the same library when they use the same effective FHS; different
roots may legitimately supply different libraries. There is no separate Glia
library signature, inventory, snapshot identity, lifecycle or delivery
protocol.

Resolve only the transitive dependencies a program requires. Whole-library
validation belongs in CI. Keep source identities consistent within one
compilation or shell session. Importing a module confers no authority.
Compiled applications carry the library code they use and need no source
library at runtime.

Package management, remote imports, independent library upgrades,
user-configured library roots and imports by CID, IPFS or IPNS address are
outside R3. See the [software distribution exploration](../explorations/software-distribution.md)
for open questions about these and other ways to publish software.

Provide immutable persistent lists and resident maps. The R3 resident
`Map` supports string keys. Admit `f32` and `f64` keys once their structural
equality and hashing implementations pass qualification. Additional key
domains, including `i32`, require qualification. The
[inventory](https://github.com/wetware/ww/issues/1101) owns public names,
key domains and profile availability. Share unchanged structure and keep
earlier versions usable across edits. A stored closure
or handle retains its identity. Copying a collection grants no additional
authority. Defer sets and persistent vectors until a workload requires them.

Use strict data-last operations. Each traversal starts afresh. Visit lists
from the head and maps in [profile order](#persistent-collections). Invoke
the callback once per visited item. Preserve the order and effects of each
curried stage. A live stream can defer callbacks until demand and share
cursor state across aliases.

- Map and filter lists in input order. The proposed iteration helper
  expects a unit result. Partial application of a traversal does not run
  its callback. Constructing that callback can itself have effects.
- A fold takes the step, seed and collection. Pass the accumulator first,
  then the element or the key and value. Empty input returns the seed.
  A stopping fold continues with `Continue next` or succeeds immediately
  with `Stop final`. A returned result value alone does not stop a fold.
  Escaping typed failure skips the suffix and produces no partial collection.
  Do not speculate past a stop or fuse passes that change observable effects.
- `Map::get key entries` returns an option. `Map::update key change entries`
  invokes `change` exactly once when the update runs, including on absence.
  Pass `None` on absence and `Some value` on presence. A returned `None`
  removes the key if present. A returned `Some value` inserts or replaces
  the associated value.
  For optional values, `Some None` stores an empty option and remains
  distinguishable from a missing key. Preserve the previous version and
  callback effects across suspension. Failure publishes no updated map.
  Never replay the callback on resumption.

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
and invokes `g`. In `a || b | f`, apply `f` to the short-circuit result.
Parenthesize a pipeline result before comparing it.
Preserve the [precedence and effect rules](README.md#forward-application).

Every match encloses its cases in braces. Indent each `case`. Use `->` for
arms and `func` bodies. Keep `let ... in`, `if ... then ... else` and
expression-valued branches. Use `rec` for explicit recursion and reserve
`and` for groups. Use `=` for binding, `==` for equality, `!` for negation,
and short-circuit `&&` and `||`. Keep `::` for module qualification and
`.` for field access.

```glia
map : ('a -> 'b !e) -> list<'a> -> list<'b> !e
let map visit items = List::map visit items
```

Infer by default. Allow separate curried signatures and local annotations
such as `let increment (x: i32) = x + 1`.
Use apostrophes for type variables and angle brackets for generic arguments.
The signature for `map` shares the callback's effects with the final invocation.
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

pub type opaque port {
  Port i32
}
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
  initializer order unchanged. The compiler and shell resolve the same source
  library when they use the same effective FHS.
- Use explicit numeric base prefixes. Leading zeroes never imply octal.
  Use `f"..."` for interpolation. Use zero-based half-open slices with
  omitted endpoints at the natural boundaries, as in `bytes[2:]`.
- Give `ww glia fmt` one canonical style. Omit a trailing comma in formatted
  sequences. Keep leading pipes and visibly indented cases. Flatten nested
  matches only with proof that scope, coverage, evaluation order, diagnostics
  and effects survive. Preserve comments. Leave uncertain cases alone.

### Declarations and arrow effects

Use the [Rust and LALRPOP parser architecture](parser.md). Select the source
profile before parsing. The extended rules below leave the bootstrap
[grammar and tokens](frontend-contract.md#first-command-grammar-866) intact.

- After a complete declaration, `let`, `type`, `record`, `alias` or `pub` can
  start the next one. Local `let` requires `in`. Only `let rec` introduces a
  group with `and`. A newline before a pipe, argument or operator allows
  continuation. Indentation does not determine scope.
- A bare signature starts at the first significant token of a top-level
  line. Allow a leading `pub`. Keep the name and single colon on the same
  line. Distinguish `::` and parenthesized parameter annotations. Require
  the matching definition immediately afterward, ignoring comments.
  Check the association after parsing. A trailing signature awaits its
  definition in the same submission. Reconsider the preceding declaration
  when editing a boundary. After `let a = f`, a new line starting with `g`
  can supply an argument until a same-line colon starts a signature.
- Separate fields and variants implicitly after a complete declaration
  item. Print one per line. A variant takes at most one payload type.
  Use a product for multiple components. In `type event { Open Net::peer Closed }`,
  `Net::peer` is the payload of `Open`. Commas still separate literal entries.
- Arrows associate to the right. In `a -> b -> c !e` only the second
  invocation carries the annotation. In `a -> (b -> c !later) !now`,
  creation has `!now` and invocation has `!later`. Reject `a -> b !e -> c`
  and suggest grouping the returned arrow. Infer omitted effects. Pin a
  grouped body after its final parameter. Reject a pin on a parameterless
  value. In the extended grammar tokenize the bang and name separately.
  Print them together. In expression position `!pure` negates a value
  named `pure`.

### Parsing and formatting

Keep the original UTF-8 spans, gaps and comments. Parse independently of
types and resolution. A diagnostic may use inferred facts to explain the
grouping or suggest an explicit edit. Never reinterpret the source.

| Source | Reading |
|---|---|
| `f[0]` and `f [0]` | Index versus application to a list. A comment also breaks contact. |
| `f x[0]` and `(f x)[0]` | Index the argument versus the call result. Postfix access binds first. |
| `f (x)[i]` and `f (x) [i]` | Pass one indexed argument versus two arguments. |
| `f"x"` and `f "x"` | Interpolation versus ordinary application. |

Apply the contact rule to slices and chained indexes too. Reject `x.[i]`.
Highlight index and list delimiters distinctly. Mark the interpolation
prefix and hole boundaries. A gap can change behavior even when
both forms type-check. For a two-parameter function, `let _ = f bytes[0] in ()`
discards a partial application. Writing `f bytes [0]` supplies both arguments
and can run the body.

In interpolated text double braces for literal braces. Require a nonempty
expression inside a single brace pair. Reject a lone closing brace. Track
nested expressions, comments, strings and interpolations when finding the
matching close. Preserve the gap in `f"{ {} }"` so the opening braces
cannot become a literal brace.

For expression braces outside string text, apply these rules in order.

1. If the next significant token is `case`, open nonempty match arms,
   including after a capitalized subject.
2. An unqualified `with` at this brace's own depth introduces an update.
   In `Ok { config with host: x }` the update is an argument.
3. After a capitalized final name, parse a named record with at least one
   field or pun. `Peer{name: x}` and `Peer {name: x}` mean the same thing,
   including when qualified as `Net::Peer`. Print the brace attached.
   Keep a space before a passed update and preserve map grouping.
4. Otherwise allow a map. Write `Some ({"key": value})` or
   `Some ({key x: value})` to pass one directly to a capitalized constructor.
   An ordinary function accepts `f {key x: value}`. If `Some {k: v}` names
   a variant, diagnose the record use and suggest grouping the map.

Reserve `if then else match case rec and pub type opaque record alias with`
in addition to bootstrap keywords. Allow the added words as members after
`::` and `.`, as in `Audit::record`. Keep bare `case` for arms in case blocks.
Preserve required grouping, meaningful gaps and comments. Derive any record
spacing lint from the formatter. Reparse and check byte idempotence.
See [interactive submission](frontend-contract.md#interactive-submission)
for incomplete input and recovery.

## Proposed clarifications

Review the escaped identifier spelling (for example `r#record`), remaining
string escapes and local constructor name collisions separately. The
following typing and initialization choices also remain proposals.

### Typing and initialization

- Apply the irrefutability rule to parameters too. A single visible
  constructor with irrefutable fields qualifies. A hidden constructor
  cannot establish a pattern outside the defining module.
- Keep opaque equality unavailable by default. Allow an explicit public
  comparison function. This prevents a representation change from silently
  changing a client's equality. Keep implicit formatting from exposing
  private fields or invoking effectful user code.
- Resolve a module's declarations across its source files before ordering
  initialization. Check explicit recursive function groups together. Reject
  other dependency cycles with a source path for the cycle. Use dependency
  order, breaking independent ties by stable library-relative path and
  declaration offset. Directory enumeration and fetch order must have no
  effect. Purity alone guarantees neither termination nor bounded cost.
  Check duplicate normalized names and permuted discovery order.

## Research and delivery

| Owner | Evidence still needed |
|---|---|
| [#870](https://github.com/wetware/ww/issues/870) | Qualify heterogeneous typed recovery, separate public bound checks and typed folding. Leave selective recovery syntax, general open-row subtraction and exact compound constants open. Test direct self tail calls at depth with effects, resource accounting and cleanup before guaranteeing constant stack. |
| [#869](https://github.com/wetware/ww/issues/869) and [#1101](https://github.com/wetware/ww/issues/1101) | Follow the [map qualification plan](decisions.md#resident-map-representation). Keep additional key domains, duplicate literal policy, private bulk construction and escaping captures subject to qualification. |
| [#1012](https://github.com/wetware/ww/issues/1012), [#1136](https://github.com/wetware/ww/issues/1136) and [#1137](https://github.com/wetware/ww/issues/1137) | Qualify bytes, builder ownership, suspended traversal, bounds failures, indexing units, text boundaries and buffering before publishing APIs. |
| [#871](https://github.com/wetware/ww/issues/871) and [#1096](https://github.com/wetware/ww/issues/1096) | Compare retained IR values and resident compiled environments with effectful initialization, rejection, interruption and cleanup. Decide post-check failure policy. |
| [#1135](https://github.com/wetware/ww/issues/1135) | Replay input, stage construction, invocation and failure in distinct traces. Include grammar and formatter boundaries above as the forms become available. |

R3 requires the installed compiler, [local source execution](https://github.com/wetware/ww/issues/1141),
persistent shell and a usable source library in the effective FHS with pinned
imports. Preserve all five bootstrap entries and distinct compile
and execute grants. Choose the supported subset through the inventory.
Pipelines follow the first command independently. The UNIX examples and the
downloader are design probes. They add no release gates. Self-hosting and
full service authoring remain later work.

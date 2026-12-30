# Source judgments and diagnostic evidence (2d.1 through 2e.1)

[`analysis::analyze`](../../glia/frontend/src/analysis.rs) checks one
command file. Pass UTF-8 source, a caller-owned revision number and a
mutable work allowance. Parsing uses the existing [arena and input
limits](parser.md). The [checker](../../glia/frontend/src/analysis/check.rs)
uses one graph transaction with [guarded planning](schemes.md#guarded-planning).
Use `analyze_with_planning` and `Planning::Full` for the same source
and replay policy with full capture discovery.

The checker accepts sequential definitions, local bindings, discards,
unqualified names, unit, contextual integer, string and Boolean literals,
wrapping arithmetic, comparisons, expression-valued conditionals,
left-associative forward pipelines, short-circuit Boolean conjunction and
disjunction, grouping, map literals, binary products, function
literals, local pair patterns, immutable lists, Option constructors,
exhaustive matches, grouped parameters, explicit
`!pure` requirements, staged calls and operations from a selected prelude.
Callers can also select ordinary pair projections, byte conversions and
option elimination independently, or up to four pinned collection
declarations through `analyze_with_pinned`.
It checks every initializer, including unused ones.

The command entry is `let main () = ...` with unit result. Multiple entry
definitions are outside this slice. Unselected qualified ordinary or pinned
names return `Failure::Unsupported`. The checker retains
parser diagnostics and distinguishes unknown names, invalid entry points,
non-callable values, type errors and exhausted resources. A limit gives
no language verdict.

## Branching

The [outgoing-link probe](../../glia/frontend/tests/fixtures/links.glia)
keeps the path predicates from [Learn Glia](https://github.com/wetware/ww/blob/5d7d7157d5874256543f667729bb9b5d124d455a/docs/glia/tutorials/frontier/index.md#L10-L14).
It replaces the lists with their lengths, so `links` infers
`string -> i32`. The [list probe](#immutable-lists) keeps the original lists.

Ordering requires the same integer kind for both operands.
Equality unifies the operands and checks the stored fields of their type.
A mismatched right operand carries its own span. An arrow or an inaccessible
opaque representation excludes equality. Tuples, options, lists and maps
require equality on all stored components. The checker computes each
nominal family's required parameters to a fixed point. A parameter used
only as a marker contributes no requirement.

`pub type opaque(eq) port { Port i32 }` lets clients compare ports and
use them as map keys. The compiler derives structural equality and
compatible hashing together. The qualifier grants no public order,
constructor access or permission to match the private representation.
Plain `pub type opaque` withholds both operations. The checker derives the
exported requirements from the defining module's stored fields, including
private recursive types. An imported field must respect its owner's
exported requirements. An ineligible representation rejects the opt-in
at `eq`.

The scheme for `let same x y = x == y` carries a comparison requirement
on the shared parameter. Instantiation copies the requirement. Refining
a constrained variable checks the new shape before publication. Module
interfaces use the frozen scheme slots to distinguish quantified variables
from captured weak variables.

Check the condition against `bool` before visiting either arm. Both arms
start in the original lexical scope and share the transaction. Unify the
false arm with the true arm at the false arm's span. Generalize eligible
functions as usual. A value bound to a conditional remains monomorphic
even when both alternatives are function literals.

`Expression::Compare` exposes the two operands and the operator span.
`Expression::If` exposes the condition, true arm and false arm in that
order. Use `Analysis::fact` for their judgments and `Analysis::effect`
for exact join operands. Prepared phrases expose the same observations.
The comparison joins left and right once. A conditional joins condition
and true arm at the prefix through that arm, then joins the false arm
at the whole span. Both joins survive physical row reuse. They describe
possible effects, including effects in an unselected literal branch.
They do not instruct a consumer to run both arms. Function results keep
their latent effects until application.

Checked IR retains the operator span, ordered operand identities and exact
join occurrences for comparisons and both conditional joins. Command
specialization and emission execute scalar comparisons and expression
conditionals. The scalar shell adapter still reports these forms as
`Unsupported`.

## Forward application

`Expression::Pipe(first, links)` represents one flat left-associative chain.
Each link retains its `|` span and stage expression. The parser places `|`
below application, arithmetic and comparisons. A local `let ... in` body
owns its pipeline, so bindings remain in scope for stages. Inline and
leading-bar multiline forms produce the same token sequence and AST.

The checker evaluates `first` once, then each stage expression once, then
invokes the stage result on the saved input before evaluating a following
stage. `Analysis::pipe` and `Checked::pipe` return ordered `PipeStep` values:
each has the pipe span, cumulative span, stage expression, a `PipeOperand`
(`Expression` for the initial input or `Previous` stage index), and a borrowed
`Application`. The stage reuses application judgments: `Application.argument`
is the input judgment, `callee` is the stage judgment, `latent` is the
invoked row, `result` is the resulting judgment and `effect` is the cumulative
effect occurrence. The inner join retains the input effect then the stage
construction effect. The outer join appends the invocation. Direct named
stages retain `JoinSource::Call` identity; partial application stages finish
construction before invocation. A mismatch points at the incompatible stage
span using the preceding result and expected input; generated temporaries
never enter diagnostics.

Pipelines are expansive. A bound pipeline remains monomorphic; explicit
function definitions and function literals retain ordinary generalization
and the value restriction. `!pure` constraints cover the cumulative effect.
`Analysis::pipe` rejects foreign expressions and makes no allocation.
`||` and `&&` are checked by [Boolean short-circuit](#boolean-short-circuit)
below; single-bar pipelines remain lowest precedence. Checked IR retains
each stage expression, `|` span, cumulative span, ordered inner and outer
joins and the exact application occurrence. The shared planner and emitter
execute flat pipelines over named/local functions and closed literal
callbacks with the supported ground representations. They preserve
input-first once-only evaluation, exactly-once stage construction, left
associativity, callback latent effects only at invocation and typed failure
short-circuiting. Computed or dynamic targets, partial applications and
capturing literal callbacks remain `Unsupported` at the stage span; named
stage functions share the general capture lowering. Executable ordinary
Cell probes are in [the forward-application checks](../../tests/glia/emission/pipe.rs).

### Forward application qualification

The 85-byte fixture below checked three application stages in an ordinary P3
Cell under both planners.

```text
let inc x = x + 1 let run () = 1 | inc | inc let main () = let _ = run () in ()
```

| Planner | Charged work | Fuel lower bound | Pages | Peak requested bytes |
|---|---:|---:|---:|---:|
| Full | 258 | 312,367 | 18 | 17,242 |
| Guarded | 198 | 294,658 | 18 | 17,242 |

The ordinary P3 parser Cell passed 1,065 cases, including six pipeline cases
(two planners times the checked fixture plus mismatch and non-callable
controls). The earlier 1,059 cases retained their outcomes and reported
checker counters; ten used one additional page and peak requested bytes were
unchanged. Fuel lower bounds changed by −2.88% to +6.79%. Native fault
injection covered 1,167 allocation attempts and 14,764 work cutoffs across
both planners and all five replay policies; 70 allocation failures truncated
optional evidence. Both production P3 frontend builds validated.

## Boolean short-circuit

`Expression::ShortCircuit(left, op, right)` represents one binary `&&` or
`||` occurrence. `op` is a `Spanned<ShortCircuitOperator>` with the exact
operator span and `ShortCircuitOperator::{And, Or}`.
`Analysis::short_circuit` and `Checked::short_circuit` return an
allocation-free, arena-checked, exact-length `ShortCircuitSteps` view with
constant-time absolute `get(index)` for each binary occurrence.
`ShortCircuitStep` exposes the original expression and enclosing span,
operator kind and token span, original left/right operands, both child
judgments and exact effect occurrences, the ordered `Join` record, the Bool
result judgment and the cumulative `prefix` equal to
`Analysis::effect(expr)`. Nested chains are separate nested nodes with
their own records; foreign, non-short-circuit, missing or stale-fact
expressions return None. Application and stage observations on operands
remain unchanged. `|` binds less tightly
than both operators, `&&` binds more tightly than `||`, and comparisons,
arithmetic and application bind more tightly still. Both operators associate
to the left, so a chain is a left-nested sequence of binary nodes with spans
covering each prefix. Inline and grouped forms preserve the same operands
and operator occurrences.

Both operands are checked in source order against `bool` regardless of a
literal left value; a mismatch points to the offending operand span. The
result is `bool` with an ordered effect join of the left operand and then
the right operand at the full node span. Both possible effects are included
even when a constant left operand would skip the right side at runtime, so
`!pure` obligations and conflict proofs include the potentially skipped
effect; exact operand effects, call occurrences and nested prefix joins
remain distinct. Runtime evaluation evaluates the left operand once and
skips the right operand only when the left determines the result (`true`
for `||`, `false` for `&&`). Expressions remain expansive; explicit
functions and function literals keep ordinary generalization and the value
restriction. Checked IR retains `Op::ShortCircuit` with operator kind, exact operator
and full-node spans, original operand identities, the ordered join and both
static effects. Command specialization and emission evaluate the left
operand once and the right operand only when selected (`true` for `||`,
`false` for `&&`); typed failure short-circuits without replay. Unselected
right operands produce no runtime invocation or effects while still
contributing static effects and purity constraints. Static effects and
purity include both operands, and execution is left-once/right-selected
without replay. The scalar shell adapter still reports short-circuit
expressions as `Unsupported`; managed programs route through the private
backend ([managed values](managed-values.md)). This slice makes no installed,
collection-lowering, representation or authority claim.

### Boolean short-circuit qualification

Native tests under both planners cover precedence (`&&` tighter than `||`,
comparisons tighter than both, `|` lowest), left associativity, exact
operator/operand spans, ordered joins, nested join identity, pipe
composition (`a || b | f` receives the short-circuit result), constant-left
purity conflicts, mismatched operands, unresolved right operands,
allocation-free observations, retained IR identity, nested/dormant spans
and exact work/allocation separation. The post-parse
fault sweep across both planners and all five replay policies covered 1,112
allocation attempts and 14,580 work cutoffs; 80 allocation failures
truncated optional conflict evidence while mandatory evidence and exact
retries matched.

The ordinary P3 parser Cell passed 1,071 cases (component 532,490 bytes),
including six new short-circuit runs (checked pipe composition, mismatch and
purity conflict under both planners). All 1,065 previous outcomes were
preserved; two cases used one additional page, peaks were unchanged, and
fuel lower bounds changed by −0.49% to +13.43%. Representative results:

| Case | Planner | Work | Fuel lower bound | Pages | Peak bytes |
|---|---|---:|---:|---:|---:|
| `pipe-short-circuit` | Full / Guarded | 229 / 214 | 372,864 / 367,374 | 18 / 18 | 18,117 |
| mismatch | Full / Guarded | 24 / 24 | 155,898 / 155,900 | 18 / 18 | 10,397 |
| purity conflict | Full / Guarded | 201 / 202 | 258,026 / 258,142 | 18 / 18 | 15,749 |

Native checked-IR, specialization and command-emission tests retain exact
operator spans and ordered joins, validate both operand static effects,
exercise exact work/allocation retry and reject corrupted plan action
identity or phase. Ordinary P3 Cell probes execute skipped and selected
right operands, nested left-associative precedence, `a || b | f` pipe
precedence, static purity rejection and independent invocation observation:
skipped right helpers are never called while selected helpers run once.
The full ordinary stage suite passed with existing executable hashes
unchanged.

## Immutable lists

The [crawler fixture](../../glia/frontend/tests/fixtures/list-links.glia)
checks the original `links` definition as `string -> list<string>`, including
duplicate paths and the empty default. The same file uses `prepend` and
`first` independently at `string` and `i32`. These are ordinary source
functions.

`[]` introduces a fresh element type. For a nonempty list the first
element determines the shared type. Check each subsequent element
against that type before visiting the next expression. Unify the final
spread with the entire list type. The occurs check rejects `[x, ..x]`.
Generalize a list value only when every element and the optional tail
are nonexpansive. Preserve captured weak variables in the scheme.
Constructing a list of functions leaves their body effects latent.

`Analysis::list` and `Checked::list` reject foreign expressions and lend
an allocation-free, double-ended iterator with an exact remaining length.
Each `ListItem` retains the expression, tail flag, judgment, original
effect occurrence and cumulative effect. The first prefix is the first
operand's effect. Each subsequent prefix joins the previous prefix with
the next operand, even for equal rows. A spread contributes one operand.
The final prefix agrees with the enclosing list effect. An empty list
has no operands.

The parser represents `[a, b]` as two cons patterns ending in an empty
pattern. In `[a, b, ..rest]` the final binder has the subject's list type.
The coverage check splits an empty list from a cons with two fields,
preserving correlations between heads and tails. A wildcard covers both
constructors. Both planners agreed with direct enumeration for all 63
nonempty subsets of six Boolean list patterns. The patterns inspect at
most two heads, so lengths zero through three cover all distinctions.

Persistent tests retain polymorphic empty lists and check rollback of
weak element refinements after a failed check or rejected admission.
The shared checked IR builder, planner and emitter lower ground
immutable-list construction, spread sharing, list patterns and saturated
`List::map`/`List::fold` with closed callbacks using private WasmGC list
layouts ([managed values](managed-values.md)). Map lowering and a production
list/map representation or profile commitment remain deferred.

### List qualification

The 485-byte list fixture checked nine application stages in an ordinary
P3 Cell. Both planners used 18 pages and peaked at 44,397 requested bytes.

| Planner | Charged work | Fuel lower bound |
|---|---:|---:|
| Full | 1,333 | 974,147 |
| Guarded | 999 | 888,485 |

Compared with the Option probe at `8d18bd02`, all 1,077 prior cases kept
their outcomes and reported checker counters. The 18 additions cover
the list fixture and eight rejections under each planner. The metered
probe grew from 537,601 to 558,023 bytes. Fifteen previous cases used
one more page and the products parse used seven fewer. Peak requests
increased in 34 cases, by at most 131,072 bytes on the partial parse.
Fuel lower bounds rose by up to 18.54% on the unfinished input with
65,534 open groups. These are cross-build observations. See the
[parser bounds](parser.md#requested-storage) for the wider state indices.

Checker fault injection under both planners and all five replay policies
covered 1,452 allocation attempts and 18,085 work cutoffs. Seventy
allocation failures truncated optional evidence. The mandatory conflict
and exact-budget retries remained intact. The small-stack controls
checked a 4,096-head pattern and a 4,096-element literal.

## Map types and literals

`Shape::Map(key, value)` represents `map<'k, 'v>`. Diagnostics use
`Constructor::Map`. Each use of a generalized `{}` has fresh key and value
variables. Keys require structural equality and compatible hashing. The
checker carries the key requirement through generalization and instantiation.
Lookup and update impose no equality requirement on values. Comparing two
maps requires equality for both keys and values.

`TypeDeclaration::key_parameters` lists the type parameters that must
remain eligible as keys, even when a constructor omits the corresponding
map field. Declaration checking propagates these requirements through
recursive groups and imported types. A low-level graph caller must call
`Transaction::check_equality` after allocating a map, substituting a
constrained template or refining a constrained parameter. Discharge
these obligations before freezing or committing. Supply the defining equality summary for local types
and the public summary for imports. An unresolved requirement blocks commit.

Each entry contains two expressions. The checker visits the key before the
value and processes entries in source order. It unifies all keys against
one key type and all values against one value type. The effect prefix
includes both expressions and preserves joins of identical rows. A map
literal qualifies for `Initializer::NonexpansiveMap` only when every key
and every value is nonexpansive.

`Expression::Map(MapEntries)` retains both expressions and the key span.
For a string literal, `key_text` contains the decoded UTF-8 bytes without
normalization. Other expressions have no literal text. The frontend keeps
every entry, including repeated keys. A replacement must retain the latest
supplied key representation in the new map. Earlier roots retain the
previous representation. The frontend does not execute replacements.

`Analysis::map` and `Checked::map` return an allocation-free `MapItems`
view. Each `MapItem` gives the judgment, effect occurrence and cumulative
prefix for the key and value. The last prefix agrees with `Analysis::effect`.
The view supports constant-time absolute indexing, double-ended iteration
and exact remaining length. Foreign expressions return `None`. Command IR
and scalar shell admission return `Unsupported` at the map literal span.
Runtime lookup, update, persistence and map equality remain outside this
checkpoint.

### Map qualification before generic keys

The 70-byte fixture `let table = {"é": 1, "e\u{301}": 2} let main () = let _ = table in ()`
checked in an ordinary P3 Cell under both planners.

| Planner | Charged work | Fuel lower bound | Pages | Peak requested bytes |
|---|---:|---:|---:|---:|
| Full | 92 | 248,636 | 18 | 12,539 |
| Guarded | 83 | 244,803 | 18 | 12,539 |

The 51-byte `map-literal-mixed` fixture reported `Mismatch` under both
planners (fuel lower bounds 189,164 and 189,166; 18 pages; peak 10,273).
The ordinary P3 parser Cell passed 1,177 cases (component 626,803 bytes),
including four map runs (`source-map` checked and mixed mismatch under both
planners). Native map fault injection covered 1,172 allocation attempts and
14,670 work cutoffs across both planners and all five replay policies; 80
allocation failures truncated optional evidence.

## Options and local patterns

The [crawler fixture](../../glia/frontend/tests/fixtures/bump.glia)
checks `bump : Option i32 → Option i32` and
`repeated : ('a * i32) → bool`. The two calls to `repeated` use a string
and a Boolean in the first field. The library inventory reserves
`increment` for the map helper. Map declarations and their callbacks are
described under [pinned collection declarations](#pinned-collection-declarations).

`None` introduces a fresh element type. `Some` preserves the exact
payload evaluation occurrence. Both use the same `Shape::Option` as
`Byte::of_i32` and `Option::fold`. A constructor is nonexpansive if
its payload is nonexpansive. A match is expansive. Each arm binds one
monomorphic instance of the subject. Arm bindings stay local.

A local destructuring pattern opens a declaration mark per name at the same
boundary before checking the single initializer. Match the complete
pattern before freezing any field. Close the marks in reverse order.
Each field of a nonexpansive initializer can generalize its local
variables. Captured weak variables remain shared. An expansive initializer
keeps all fields monomorphic. The enclosing expression accounts for
initializer effects once. Reading a field does not run the initializer.

`Expression::Match` retains the subject and ordered pattern/body pairs.
`Expression::Destructure` retains the pattern, initializer and body.
`Analysis::pattern` and `Checked::pattern` validate arena identity and
return the original type handle and optional source binding ID. Follow
`PatternKind` children for the payload or specific field. On each case
root, `PatternFact::arm_effect` identifies the cumulative join through
that arm. The final join agrees with the enclosing expression even
when several calls share one physical row. The shared plan and emitter lower
exhaustive ground matches and local pair destructuring by selecting the
first matching arm with private WasmGC layouts for managed values
([managed values](managed-values.md)).

For nominal constructors, `Fact::constructor` and
`PatternFact::constructor` identify the declaration and constructor ordinal.
For an ambiguous capitalized local `let`, `Expr::let_pattern` supplies the
possible pattern. A checked pattern fact selects the destructuring reading.
Consumers use the checked facts even for names such as `Some` and `None`.

A retained operation needs its defining source table or session alongside
the ID. Slots and revisions can repeat across owners. In a session,
`Checked::declaration` retrieves the published generation by ID after a
later declaration reuses its name. For linked input, the compiler-private
`analysis::linked_declaration` searches only the validated dependency
closure of the selected root. Both paths through a diamond share the same
declaration. Lookup charges each link and declaration group visited.
Only the defining analysis supplies private or opaque layouts. Client
comparisons use `public_equality`, including for public wrappers around
opaque fields.

The [coverage check](../../glia/frontend/src/analysis/check/patterns.rs)
starts with one row per arm. Each column describes one remaining field.
Decompose tuples together and split Boolean, Option, list and nominal
columns by constructor. Never unfold a recursive family to enumerate its values. Carry binders into every compatible branch. A row of binders
covers its domain. An empty matrix leaves a gap. This preserves correlations
such as the missing `(Some _, None)` in `(None, _)` and `(_, Some _)`.
Every split reduces the remaining constructor count along that path.
Nested matches use explicit work stacks. Coverage can take exponential
work across independent fields. Duplicate-name checks and repeated field
planning can take quadratic work. Charge visits, spelling comparisons and
row copies against the current transaction. Allocation and work failures
return a resource error. The checker reports missing coverage, refutable
local components and repeated names as source errors. Redundant arms
are still checked and contribute effects.

### Qualification

The ordinary Cell replay of `bump.glia` checks four applications. Each
mode used 18 pages with a peak of 30,420 requested bytes.

| Planner | Charged work | Fuel lower bound |
|---|---:|---:|
| Full | 680 | 618,062 |
| Guarded | 590 | 590,751 |

Compared with the branching probe at `c81ce506`, all 1,059 previous
cases kept their outcomes and reported checker counters. The 18 new
cases cover the fixture and eight rejections under each planner.
The metered probe grew from 513,214 to 537,601 bytes. Twelve existing
cases used one more page. Six syntax rejection cases requested 168 more
peak bytes. Fuel lower bounds changed by −2.80% to +17.84%. The largest
increase occurred on 65,534 open groups at EOF. These are cross-build
observations from `make test-glia-parser`. They establish no production
fuel guarantee or executable pattern behavior.

## Pinned collection declarations

Callers can select four pinned source/prelude declarations outside the five
ordinary bootstrap entries. `analyze_with_pinned` accepts an optional
operation prelude and a slice of `PinnedDeclaration { kind, origin }` values.
`PinnedKind` names `List::map`, `List::fold`, `Map::get` and `Map::update`.
The caller supplies and authenticates each revision-qualified `Origin`; the
checker performs no module loading or authentication. Selection order is
preserved and up to four declarations may be supplied. Duplicate kinds,
repeated sites in one revision, reversed spans and oversized inventories
return `Failure::InvalidHandle` before RHS checking. An unselected qualified
name remains `Failure::Unsupported`; operation prelude names are independent.

The schemes are exact and curried. An unmarked top-level arrow is pure
construction; the final application exposes the shared callback row `e`.

| Pinned name | Scheme |
|---|---|
| `List::map` | `∀ a b e. (a → b !e) → list<a> → list<b> !e` |
| `List::fold` | `∀ s a e. (s → a → s !e) → s → list<a> → s !e` |
| `Map::get` | `∀ k v. k → map<k,v> → option<v>` |
| `Map::update` | `∀ k v e. k → (option<v> → option<v> !e) → map<k,v> → map<k,v> !e` |

Each installed declaration has fresh type variables. Both map schemes
require key eligibility for `k`. Each callback scheme shares one fresh
effect row between the callback's latent arrow and the final invocation.
Each use instantiates independently.
Callback construction is pure; evaluating the final argument adds the
possible callback row, including typed failures such as
`fail(WriteError)` from `Map::update`. A bound partial application stays
monomorphic and retains its weak type and row identities, so incompatible
later uses return `Mismatch`; explicit function definitions and function
literals keep ordinary generalization and the value restriction. `Map::get`
is pure and returns `option<v>`. `Map::update`'s callback input and output
share `option<v>`; runtime exactly-once invocation, insertion, removal,
failure preservation and persistence remain lowering obligations. `!pure`
conflicts retain the requiring `perform` occurrence and selected pin.

`Analysis::pinned(id)` compares the complete graph binding ID and returns
the ID, kind and borrowed revision-qualified origin; `Analysis::pinneds()`
includes unused declarations in selection order. Source aliases retain their
own source facts and aliases to a pinned binding remain source-only when
queried through `Analysis::pinned`. `Analysis::binding` skips the installed
prefix with checked arithmetic and rejects foreign, stale or mismatched IDs.
The checked IR builder returns `Unsupported` for a referenced pinned name
after verifying its exact registered ID and graph origin; stale IDs or
origin mismatches remain `InconsistentAnalysis`, and unused declarations do
not block otherwise supported IR. A recognized partial or saturated
collection application reports `Unsupported` at its outer call span before
its callee or children; nested collection calls therefore report the outer
call first, while standalone pinned references and alias RHS occurrences
keep the qualified pinned-name span.

The nonempty profile pays one bound check, `2n` validation/storage units and
`n(n−1)/2` pair comparisons, at most six for four entries. Validation and one
fallible reservation precede scheme construction; freezing, replay and
lookup use the existing graph limits and work accounting. Lookup charges
module checks, candidates visited and compared spelling lengths, including
misses; failures never refund work. An empty selection allocates nothing.
On a unit command with all four declarations unused, native checks measured
547 work units and 42 allocation requests under full planning and 234 units
and 40 requests under guarded planning; both retained 6,132 requested bytes
with a peak of 7,828. The pinned post-parse fault sweep under both planners
and all five replay policies covered 3,764 allocation attempts and 80,564
work cutoffs; 140 allocation failures truncated optional conflict evidence
while mandatory evidence and exact-budget retries matched.

### Collection checker probes

The [fixture corpus](../../glia/frontend/tests/fixtures/collections)
starts from Bandung's 33 cases at `c2d1ff5e`. The map schemes now quantify
the key type. The key mismatch case uses a string-keyed map because
`Map::get 1 {}` now infers an integer key. The native
[probe test](../../glia/frontend/tests/pinned.rs) runs all 33 rows under both
planners: 18 checked and 15 rejected per planner (11 `Mismatch`, three
`Conflict` and one `NotCallable`), for 36 checked and 30 rejected runs total.
The former blocked row `pipe-short-circuit` is checked under both planners now
that the short-circuit checkpoint (#1292) is merged. No probe uses duplicate map keys.
The unit tests additionally check the exact four scheme shapes, explicit
origins and births, independent type and row instantiation, weak partial
applications, invalid profiles, unused inventory work, `Unsupported` IR
source spans for pinned references and unused alias RHS occurrences,
stale/mismatched/unregistered guard failures, distinct resource failures,
and callback effect rows (`step` and `call` for `fold-order`,
`fail(WriteError)` for `map-update-failure`). Runtime lowering
and authenticated module loading remain separate.

### Collection call observations

`Analysis::collection` and `Checked::collection` return a `CollectionCall`
for recognized pinned collection `Expression::Apply` stages, including
partial applications and `Map::get`. Allocation-free indexed
`CollectionArguments` expose each supplied source argument with its exact
fact judgment/effect, cumulative stage prefix and existing `Application`
stage; the final supplied prefix equals `Analysis::effect(expr)`. Saturated
calls additionally expose `CollectionInvocation` with the exact final-stage
`Application`, outer `Join`, `latent_effect` (`join.right`) and result
prefix. `Map::get` has no callback; other schemas appear once their callback
argument is supplied. `CallbackSchema` retains kind, order, count, stop
policy, exact callback expression and span, `CallbackConstruction`, ordered
`CallbackParameters`, invocation result judgment and latent row, target
evidence and static `CallbackEffectSites`. Current schemas use
`CallbackStop::None`; `List::map` and `List::fold` use `ListHeadFirst` with
`ZeroWhenEmpty`, while `Map::update` uses `UpdateOnce` with
`ExactlyOnceIncludingAbsence`. `CallbackTarget` distinguishes `Literal`,
`Reference { expression, instance, binding, declaration, origin, formals,
body, parameters }`, and `Unsupported { expression, reason }`; the reference
retains its original target expression, instance, binding, declaration,
borrowed origin and source formals, while construction, latent row, result
judgment and available sites remain on the schema for unsupported forms.

`CallbackEffectSites` is a compact checker-built index of direct static
callback-body effect occurrences, constructed once after checking when
pinned declarations are selected. Precomputation charges its expression and
definition scans, sorting, validation and storage, and fails through the
ordinary work and allocation limits. Sites include each expression in the
callback body (excluding nested literal functions and named local function
definitions) whose own effect join is non-empty and has its full span; proved
empty construction joins are omitted. Each `CallbackEffectSite` retains its
expression, span, exact effect occurrence, ordered join and an optional
`OperationUse`: `Some` only for a direct source `Perform`, and `None` for
named effectful helper calls and compound effect-bearing expressions such as
`Let`, `If`, `ShortCircuit`, `Match`, `Apply` and pipes. Sites are ordered by
their exact checker join occurrence index. Each `prefix` is the earliest
checker join occurrence whose operand tree covers the preceding direct sites
through that site, rather than a span-containment choice; this preserves
condition/arm prefixes, alternative branch accumulation and sequential let
joins. Indexed access validates exact prefix membership: the prefix join's
revision source, exact origin span, exact result operand with matching join
index, and owner body identity with span containment. Indexed access,
remaining length, iteration and double-ended iteration are allocation-free
and constant-time; foreign expressions, non-collection expressions, missing
or stale facts, changed joins, corrupt prefix fields or mismatched operations
return `None`. Empty collections retain static sites; pure or absent callbacks
have none. `MapVersionedProfile` remains unexposed until a frozen map profile
is approved.

The same post-check pass records ordered collection entries plus a sorted
definition binder-span index and computes capture discovery once by sweeping
function boundaries and bound name occurrences. No observation call scans
arena definitions or expressions. Precomputation charges its definition and
expression scans, sorting, binary searches, group and `let` traversal,
validation and retained storage. `Analysis::collection` and
`Checked::collection` use a bounded binary search over the ordered entries
plus bounded argument and callback work, and validate live facts, joins,
registrations and named target identities. Many-callback native tests cover
linear precompute work, exact work-limit cutoffs, deterministic retry after
every allocation request and corrupt prefix join fields.

The checked IR builder observes every expression once, charges the collection
lookup bound per expression, argument-bounded observation work per call, span
storage and the outer-span lookup bound, and retains only disjoint outermost
collection-call spans. Each expression then uses one bounded lookup for
rejection at its enclosing outer call span; stale, missing and resource
failures keep their existing precedence.

The combined ordinary P3 parser Cell passed 1,177 cases (component 626,803
bytes). Its 66 pinned runs cover all 33 probes under both planners: 36
`checked`, 22 `Mismatch`, six `Conflict` and two `NotCallable`; all used 18
pages and peaks ranged from 10,130 to 43,645 requested bytes. Representative
pinned Cell measurements:

| Probe | Planner | Work | Fuel lower bound | Pages | Peak bytes |
|---|---|---:|---:|---:|---:|
| `map-types` | Full / Guarded | 1,708 / 1,262 | 890,401 / 760,100 | 18 / 18 | 27,204 |
| `fold-types` | Full / Guarded | 1,696 / 931 | 926,013 / 709,390 | 18 / 18 | 33,910 |
| `map-independent-types` | Full / Guarded | 2,605 / 1,890 | 1,286,197 / 1,082,839 | 18 / 18 | 43,645 |
| `map-reject-pure` | Full / Guarded | 1,296 / 1,108 | 794,213 / 739,898 | 18 / 18 | 25,318 |

The former blocked `pipe-short-circuit` row is checked under both planners
(work 162 / 148, fuel lower bounds 322,344 / 316,446, peak 15,263 / 15,257)
and is included in the 66 pinned runs. These cross-build measurements include
test and grammar layout changes and do not qualify execution, representation
or production resources.

## Observing a failure (2e.1)

`analysis::Failure::observation()` and `command::Failure::observation()`
return the same [borrowed view](../../glia/frontend/src/diagnostic.rs).
Use `stage` and `class` together. The same unsupported name can stop
checking when unselected or stop checked IR construction after selection.
An unexplained missing fact instead indicates inconsistent analysis.

| Stage | Available evidence |
|---|---|
| Parse | Source revision, range, line, column, expectation and optional token excerpt. Input, token and allocation limits are resource failures. |
| Check | Source site when available, the callee constructor for `NotCallable`, expected and actual constructors on mismatch, or the selected effect proof. Invalid handles and global limits have no invented site. |
| IR, specialization, emission | The failing stage's original error. An unsupported use differs from a resource failure, inconsistent analysis or invalid emission plan. An action index is not a byte offset. |

`primary` copies at most one revision and half-open byte range.
`detail` exposes the recorded facts without rechecking the program.
Observation takes constant time, makes no allocation and needs no live
graph. The caller must keep the failure alive. IDs in failed trials
describe past occurrences. Never use them to query a new transaction.

For `Detail::Conflict`, keep the primary constraint distinct from the
requiring operation and selected explicit pin. `Conflict::evidence()`
borrows the typed label, operation site, pin and at most `MAX_EVIDENCE`
steps in proof order. The first step's replay and the pin's replay can
identify different instances. Each replay keeps its original site,
use, binding, declaration and optional derivation. A derived inclusion
is not a written constraint. Equal spans do not establish equal identities.
Keep `Pin::multiple` and `truncated` independent. A missing pin supplies
no evidence of an explicit annotation.

The [rollback controls](../../glia/frontend/tests/pins.rs) distinguish a
failed use of a writer from a constraint installed by an earlier partial
application. The [fault sweep](../../glia/frontend/src/analysis/retention_faults.rs)
checks that loss of optional detail preserves mandatory evidence.
Failure to reserve mandatory storage yields a resource failure.

### Non-callable values (2e.2a)

`Failure::NotCallable { site, actual }` identifies the callee at the
failed application stage. For `f () 1` where `f ()` returns unit, the site
covers `f ()` and `actual` is `Constructor::Unit`. The observation exposes
that site as `primary` and the constructor as `Detail::NotCallable { actual }`.

`Checker::apply` copies the outer constructor from the shape it already
resolved. A variable can still refine to an arrow. Only a known
non-function reaches this failure. The constructor survives rollback
without retaining a graph handle or repeating inference. `Pair` and
`Option` identify the outer form only. The failure contains no component
types, argument type or history of earlier refinements.

### Presentation boundary

[Tooling #1077](https://github.com/wetware/ww/issues/1077) can consume
the view synchronously before the failure is dropped. Match excerpts
to the exact revision and validate byte ranges and UTF-8 boundaries.
Report missing proof detail separately from display truncation.
The Rust enums and transaction IDs do not specify stable report codes,
severity, JSON encoding or process status. Text rendering, source scans
and output limits remain separate from observation.

The current mismatch has no prior-use site. `Unresolved` lacks the
lookup namespace. Do not infer those facts from spelling or explanatory
text.

## Reusing the result

- `Analysis` borrows the exact source and owns its parsed file. The
  committed graph is available only through a shared reference. No new
  transaction or inference pass is needed to inspect types or effects.
  `Graph::resolve` and `Graph::inspect` validate handles and charge the
  reader's allowance. Inspecting a row exposes its expression. An unknown
  stays flexible subject to the retained equalities.
- `Analysis::definitions` pairs top-level syntax and bindings in source
  order. `Analysis::fact` indexes facts by expression occurrence and checks
  arena identity. A local let records the introduced binding. Use
  `Analysis::parameters` for a function binding and `Analysis::literal_parameters`
  for a literal expression. Both return parameter types and binding IDs
  in source order. Unit patterns have no ID. Read each
  binding's judgment, scheme correspondence and use sites through the
  existing graph APIs. IDs from another analysis fail even at the same
  revision and byte offsets.
- Each expression records its lexical scope, type and immediate effect.
  Scope links walk visible `BindingId` values from nearest to oldest.
  An initializer sees the previous scope. Its binder becomes visible
  after checking and a discard never enters lookup. A reference records
  the particular `InstanceId`. Groups preserve that occurrence.
- A function declaration starts before the checker allocates its parameters.
  Each parameter has one monotype. Later parameters shadow earlier ones.
  The checker builds arrows from right to left. Only the innermost arrow
  receives the body effect. Constructing the function and supplying fewer
  than all grouped parameters invoke no body effects.
- Function declarations, function literals and nonexpansive products use
  the [scheme rules](schemes.md). Parentheses preserve eligibility.
  Direct aliases inherit their target's scheme. A computed value such as
  `keep ()` remains monomorphic even when construction is pure.
  `let id x = keep () x` generalizes the eligible argument type.

## Caller-selected bootstrap declarations (2d.7)

Pass a slice of [ordinary declarations](../../glia/frontend/src/analysis/ordinary.rs)
to `analyze_with_ordinary`. The caller can select the five bootstrap declarations
and six I32 bit operations independently of the operation prelude. The existing `analyze_with_projections`
adapter accepts up to two projections. `analyze_with_pinned` separately selects
up to four pinned collection declarations described above.
Unqualified names use lexical scope. Qualified names require an exact
selected module and member. Only operation signatures participate in
`perform` lookup, even for an identical qualified spelling. Neither inventory
grants runtime authority.

| Qualified name | Ordinary scheme |
|---|---|
| `Pair::first` | `∀ a b. (a × b) → a` |
| `Pair::second` | `∀ a b. (a × b) → b` |
| `Byte::of_i32` | `i32 → Option Byte` |
| `Byte::to_i32` | `Byte → i32` |
| `Option::fold` | `∀ a b ε. b → (a →{ε} b) → Option a →{ε} b` |

An unmarked arrow in this table has an inferred empty row. The installer
never creates an explicit purity pin. It freezes each function before
checking source definitions. Each use follows ordinary instantiation,
unification and application. A direct alias inherits its target's scheme.
A bound partial application stays monomorphic even when its evaluation is
pure. Captured weak types and rows remain shared through closures.

Each fold instance shares one input variable between the option element
and callback domain. A separate variable ties the fallback to the callback
result and final result. The callback and final arrow share one fresh
effect row. If evaluating the fallback, constructing the callback and
evaluating the option have effects D, K and V respectively, a direct call
has these cumulative judgments.

| Prefix | Type | Immediate effects |
|---|---|---|
| `Option::fold d` | `(a →{ε} b) → Option a →{ε} b` | D |
| `Option::fold d k` | `Option a →{ε} b` | D ∪ K |
| `Option::fold d k v` | `b` | D ∪ K ∪ V ∪ ε |

The checker joins each argument before that stage's latent effect. The
first stage also includes any callee evaluation. Only the final invocation
exposes the callback body. Returning another function leaves its effects
latent until a further call. A bound partial retains its initializer
effects once. Calling the partial does not recheck its initializer.
The checker retains distinct occurrences for equal labels. Only the
direct first stage has the external reference's call identity.

Every representable i32 argument has result type `Option Byte`.
Producing `Some` for 0 through 255 and `None` otherwise requires execution.
Static checking includes the fallback even for a known in-range argument
and admits callback effects even for an out-of-range argument. It does
not decide which option case occurs or execute the callback.

These five schemes are a bootstrap boundary. The caller supplies and
authenticates revision-qualified origins. The registry does not import
modules, infer authenticity from names or choose a library generation.
[Source-library ownership](https://github.com/wetware/ww/issues/1101),
[authenticated packaging](https://github.com/wetware/ww/issues/1120)
and [pinned resolution](https://github.com/wetware/ww/issues/1121) remain
separate. A later source library must preserve these observable contracts.

### I32 and U32 bit operations

The checker accepts six caller-selected ordinary declarations per module.
The image prelude still selects its original entries. The command and phrase
planners do not yet execute these operations.

| Qualified name | Pure scheme |
|---|---|
| `I32::bit_and`, `I32::bit_or`, `I32::bit_xor` | `i32 → i32 → i32` |
| `I32::shl`, `I32::shr` | `i32 → i32 → i32` |
| `I32::popcount` | `i32 → i32` |
| `U32::bit_and`, `U32::bit_or`, `U32::bit_xor` | `u32 → u32 → u32` |
| `U32::shl`, `U32::shr` | `i32 → u32 → u32` |
| `U32::popcount` | `u32 → i32` |

Both shifts take the count first and fill vacated bits with zero. Only
the low five count bits participate, so `I32::shr 31 (-1)` yields 1.
The [integer evaluator](../../glia/frontend/src/numeric.rs) preserves the
logical kind even when two kinds use the same storage width.

### Resource accounting

An empty selection costs no registry allocation. A nonempty selection
pays one bound check. For n valid slots, the checker prepays 2n units
for validation and storage plus n(n−1)/2 comparisons. The full
17-entry registry costs 136 comparisons. The five bootstrap entries cost ten.
Duplicate kinds, repeated sites in one revision, reversed spans and
oversized inventories return `Failure::InvalidHandle`. Validation precedes
scheme construction. One fallible reservation stores the entries.
Graph construction, freezing and replay use their existing limits.
Lookup charges each module check and each candidate visited, plus the
length of each same-length source string compared, including misses.
Failure never refunds work.

## Ordinary projections (2d.6b)

For each projection the checker allocates two fresh variables and shares
the selected one with the arrow result. Binding a computed projection such
as `let g = Pair::first (id, id)` remains subject to the value restriction.

The argument contributes both field evaluations in order. Discarding a
field does not discard its effects. Selecting a stored function leaves
its body effects latent. A subsequent call contributes those effects at
its own stage. Use `Analysis::pair` for field occurrences and
`Analysis::stages` for each application. Neither needs a special projection
expression or a second inference pass.

### Downstream identity checks

Read `Fact::reference` and `Graph::instance` for the use site and referenced
binding. Source aliases retain each immediate `BindingKind::Alias` edge,
matching `Graph::initializer`. Follow `Graph::correspondence` to the original
declaration. `Analysis::projection` returns the registered ID, selected field
and borrowed origin on exact ID equality. A higher-order parameter call
retains the parameter identity even when a projection supplied the value.

`Analysis::ordinary` checks the full registered ID and returns its kind
and borrowed origin. Source aliases remain source-only, even for an
external target. `Analysis::ordinaries` includes unused entries.
Zero to five graph bindings precede the source table. `Analysis::binding`
subtracts the prefix with checked arithmetic and compares the complete ID.
`Analysis::projections` filters the complete prefix in selection order,
including unused projections. A bounded pre-count preserves exact
remaining length without allocation. Numeric indices, spelling and
missing source facts cannot establish external ownership.

The [checked IR builder](../../glia/frontend/src/ir/build.rs) validates
each reference and alias edge, including unused aliases, local aliases and
top-level alias chains. Alias resolution uses one charged rule bounded by the
declaration count; malformed cycles yield `InconsistentAnalysis`. It checks the
graph handle and the source binder's revision and span. When no source binding
matches, the builder accepts only an exact registered ordinary or pinned
declaration identity and origin; standalone ordinary values and unused aliases
yield `Unsupported`, while direct calls and used ordinary alias chains lower.
An unexplained gap, stale ID or origin mismatch yields
`InconsistentAnalysis`. Operation uses require a validated
`OperationDeclaration` contract for the exact declaration. The
[frontend source tests](../../glia/frontend/tests/source_ordinary.rs) and
[focused IR tests](../../glia/frontend/src/ir/tests.rs) cover these
boundaries. The [command profile](../../glia/frontend-cell/src/prelude.rs)
selects `IO::read_byte`, `IO::write_byte` and `IO::write_string` with explicit
operation contracts. The original `Byte::of_i32`, `Byte::to_i32` and
`Option::fold` declarations retain their revision 3 sites. Revision 5 adds
the following pure operations. FHS compilation assigns the combined
inventory its own source slot. A source module owns its namespace and
takes precedence over the predeclared operations.

| Function | Type | Result |
| --- | --- | --- |
| `String::bytes` | `string -> bytes` | Original UTF-8 bytes without normalization or copying |
| `String::len` | `string -> i32` | Number of bytes |
| `Bytes::len` | `bytes -> i32` | Number of bytes |
| `String::get` | `string -> i32 -> Option Byte` | Byte at the zero-based offset, including continuation bytes |
| `Bytes::get` | `bytes -> i32 -> Option Byte` | Byte at the zero-based offset |
| `String::rune_count` | `string -> i32` | Number of Unicode scalar values |
| `Bytes::is_utf8` | `bytes -> bool` | Whether the entire range is valid UTF-8 |

Both `get` functions return `None` for negative offsets and offsets at or
beyond the byte length. Other checker callers keep their own selections.

### Byte command and ordinary lowering

The Cell and [command builder](../../glia/frontend/src/ir/build.rs) share
[one declaration inventory](../../glia/byte_prelude.rs). `Prelude` carries
explicit `OperationDeclaration` contracts whose revision, exact
declaration-name span, kind, signature and effect row are validated during
checking. The builder looks up the contract by the exact resolved
`OperationId` and rejects a missing contract as `Unsupported` at the perform
span; spelling, signature-only matching and ordinary-library source text
never identify a primitive. Each use retains its selected declaration,
original argument and ordered effect occurrence. The signature distinguishes
`fail(ReadError)` from `fail(WriteError)`. No declaration grants access to a
stream.

Ordinary bootstrap declarations (`Byte::of_i32`, `Byte::to_i32`,
`Option::fold`, projections) are selected through `analyze_with_ordinary`
and recognized by resolved binding identity. Direct calls and used alias
chains lower; standalone ordinary values and unused aliases are rejected by
the IR builder with their source spans. The unified plan represents `Byte`
and `Option Byte` as unboxed i32 values with the private `None` sentinel 256,
lowers `Byte::of_i32`, `Byte::to_i32`, `Option::fold` and read/write/write
string actions, and propagates typed failures without replay. Effectful named
helpers and named/top-level or lexical captures use the same shared call and
capture lowering as other representations; closed `List::map`/`List::fold`
callback captures remain rejected. The [focused frontend tests](../../glia/frontend/src/ir/tests.rs)
cover contract validation, exact limits, retry and deterministic output; the
[execution tests](../../tests/glia/compiler.rs) cover byte and mixed programs.
the [command emitter](core-emission.md#byte-output) and production emission
suite qualify ABI v2 reads/writes and failure prefixes.

## Ordered products (2d.6a.2)

The checker schedules the left field, the right field and then one
construction. Both fields start in the same lexical scope. Type refinements
from the left are visible on the right. A static error stops the check.
A possible escaping failure on the left still requires checking the right.
The deferred task allocates one `Shape::Pair(left, right)` with the original
type handles. It imposes no equality between the fields. Two occurrences
of one parameter can still share a type.

The result joins the immediate evaluation effects in field order. Arrows
inside the product keep their latent effects. The join retains both
occurrences even when both physical rows coincide. A pinned body keeps
the binary endpoint. `Analysis::pair` reads the parent expression, span,
judgment and result operand plus both child expressions, judgments and
operands directly from syntax and facts. It allocates nothing and rejects
foreign handles, groups and other non-pairs. A group forwards its child's
judgment and effect without a second construction.

A name, unit, integer literal or function literal is nonexpansive. Groups
preserve this classification. A product qualifies exactly when both fields
qualify recursively. The checker records the result on each completed fact
and freezes an eligible product as one scheme after checking the whole RHS.
It remains a `BindingKind::Value`. Captured types and rows stay shared.
Generalization never runs the initializer again. A direct alias inherits
the original scheme or monotype.

For example, separate uses of `(id, g)` can refine the local instance of
`id` independently while preserving the weak type of an earlier computed
`g`. In contrast, `(id, discard ())` stays monomorphic even when the call
has an empty effect. Arithmetic, calls, local lets and performed operations
in either field block generalization through all enclosing products.
This conservative bootstrap rule uses one capture proof for shared variables.
It defers more permissive nonexpansive lets and variance-based generalization.

The [checked IR](../../glia/frontend/src/ir/build.rs) records each product
as two ordered child indices and a borrow of the exact committed join.
The child nodes retain their original judgments, including shared type
handles and latent arrow effects. Construction charges two additional
edges per product and requires no separate product table.

The shared [type table and planner](../../glia/frontend/src/ir/value.rs)
resolve ground products to interned structural `TypeKey::Pair` values and
materialize them as private nullable WasmGC structs; unit fields are omitted
from the machine layout. Field evaluation order, once-only construction,
saved-left suspension and pair projection/destructuring selectors are owned
by the shared plan. Products containing function values, arrows or other
non-ground runtime types remain `Unsupported` during specialization
([managed values](managed-values.md)). The [focused frontend tests](../../glia/frontend/src/ir/tests.rs)
and [execution tests](../../tests/glia/compiler.rs) observe pair order,
projection and layout; forced collection, failure and component behavior are
qualified by the managed emission tests ([managed values](managed-values.md)).

## Staged calls

`Analysis::stages(expr)` replaces the single `Fact.application` field.
It pairs each argument occurrence with its `Application` in source order.
Each record retains both input judgments, the invoked latent row, the
cumulative result judgment, the ordered join operand and the source span
from the callee through that argument. The final result is the expression
judgment. The checker evaluates the callee first. It checks and applies one
argument before scheduling the next. Failed stages stop the traversal.

The parser gives each argument its own expression occurrence. Its fact
indexes one entry in the analysis-owned stage table. This keeps the
association unambiguous when evaluating an argument appends nested stages.
A lookup checks arena ownership. Walking a call takes linear time in its
argument count. The checker keeps one pending application per active call.

For a named call, the checker uses the resolved arrow to check the argument
and obtain the result type. It reads the instance's own node for
[call provenance](schemes.md#logical-joins-and-physical-rows-2c4).
If that node stores an arrow, the application fact and the final join
retain its latent handle. The join records `JoinSource::Call` even if a
different arrow won a merge. Unification equates the two latent rows.
If the instance node still stores a variable, only its representative
has an arrow. The checker uses the resolved row without a call link.
Subsequent stages consume the preceding result and its join operand.
They do not reuse the initial reference's call identity.

In [the higher-order fixture](../../glia/frontend/tests/fixtures/apply.glia),
`apply` has type `∀a b ε. (a →{ε} b) →{} a →{ε} b`. The literal bound to
`id` has type `∀a. a →{} a`. The two references to each function instantiate
independently. The graph retains two fresh callback rows. Unifying each
callback with its corresponding `id` equates its row to the empty row.

| Expression | Result type | Cumulative effects |
|---|---|---|
| First `apply id` | `i32 →{ε₁} i32` | ∅ |
| `apply id 42` | `i32` | ε₁ = ∅ |
| Second `apply id` | `unit →{ε₂} unit` | ∅ |
| `apply id ()` | `unit` | ε₂ = ∅ |

The body of `main` joins both constrained rows. Its type is
`unit →{} unit` modulo those equalities. Inspecting the stored row
expression alone need not yield a fixed empty row.

## Selected operations and `perform` (2d.3)

Pass a [`Prelude`](../../glia/frontend/src/analysis/operations.rs) with
its own source and revision to `analyze_with_prelude`. Use
`analyze_with_prelude_and_planning` to select the planner explicitly.
Use distinct revision numbers to disambiguate diagnostics. The checker
parses the command and prelude separately with `parse_file_for_check` and
`parse_prelude`. Each input has its own parser limits. Both contribute
to memory use while live. The caller selects declarations independently
of runtime implementations, permissions and capabilities.

The checker accepts `unit`, `bool`, `string`, `i32`, `Byte` (also `u8`) and one level of `Option` over
those types. It rejects duplicate operation names at the second declaration
with `Failure::DuplicateOperation`. An unsupported type reports
`Failure::Unsupported` in the prelude, even for an unused declaration.
All name comparisons use the optional module and the member separately.
An ordinary function cannot satisfy an operation lookup. With a selected
prelude, even an empty one, an unknown operation reports
`Failure::Unresolved` at its name. Without a selected prelude the existing
entry points continue to report `Failure::Unsupported` for `perform`.

1. Resolve the name to an analysis-local `OperationId`. The ID uses the
   transaction stamp and declaration index. Rechecking identical bytes
   creates distinct IDs. `Analysis::operations` lists declarations in order.
   `Analysis::operation` rejects foreign IDs. `Analysis::prelude` supplies
   the source and revision for declaration spans.
2. Schedule the argument once and consume its stored judgment. Unify the
   argument with a fresh copy of the input type at the argument span.
   Construct the declared result type. Each occurrence gets its own fixed
   effect row with typed labels. Its origin is the requiring `perform`
   expression. This keeps the use site in a conflict after rollback.
3. Join the argument evaluation on the left with the operation row on
   the right. `Analysis::performed(expr)` retains that ordered join,
   both judgments, the declaration ID, the declared row and the use span.
   Read the name and argument spans from `Expression::Perform` on the same
   occurrence. The checker retains the join even after an empty operand
   disappears from the physical row.

The [source controls](../../glia/frontend/tests/fixtures/operation_cases.rs)
use caller-supplied signatures. The following effects describe evaluation
of the expression, including earlier stages of the same application.

| Expression | Result | Immediate effects |
|---|---|---|
| `apply (func x -> x) 0` | `i32` | ε₁ = ∅ |
| `ignore emit` | `unit` | ∅ |
| `apply emit ()` | `unit` | ε₂ = {output} |
| `emit (perform IO::read_digit ())` in the grouped fixture | `a →{output} unit` | {input} |
| Each subsequent `write ()` | `unit` | {output} |
| `make ()` in the returned-function fixture | `i32 →{output} unit` | ∅ |
| `make () (perform IO::read_digit ())` | `unit` | {input, output} |
| `perform Log::read (perform Sensor::read ())` | `unit` | {input, suspend, fail(ReadError), output, fail(WriteError)} |

The two uses of `apply` have independent callback rows. The grouped
fixture constrains the unused parameter to `unit` on the first call of
the bound partial application. The body effect occurs on each completed
call. The argument effect belongs to construction alone.

### Recovering a writer after a merge

In the [writer regression](../../glia/frontend/tests/fixtures/operations.rs),
`left ()` and `right ()` each return a local function `k`. Both use the same
operation declaration. One performs a write of 7 and the other writes 8.

```glia
let defer f = func () -> f ()
let main () =
  let g = left () in
  let ret () = g in
  ret () (let _ = defer g in ())
```

Checking `defer g` changes the representative of the first stage's
result arrow. Constructing the deferred function has an empty effect.
The direct control `g ()` keeps the original fixed row and
`JoinSource::Call`. The computed control and the second stage retain
`JoinSource::Row` with the winning arrow's latent variable.

The test first follows the reference to `ret`, its captured use of `g`,
the initializer's producer binding, and the producer's returned `k`.
Nested instance correspondence and the joins for `k` identify the exact
`OperationUse`. Swapping producers changes the selected occurrence.
The test then checks the equality between the winning latent row and
the selected writer's fixed row. Both candidates carry `output`.

This establishes a static path for these straight-line calls. An indirect
row alone supplies no call ID or general execution trace. The
[operand-order fixture](../../tests/glia/conformance/m1/operand-order.glia)
checks ordered joins across the callee, supplied arguments and returned
functions. Observing `1234`, once-only argument evaluation and actual
runtime authority requires execution of lowered programs.

## Explicit purity (2d.4)

An annotated definition constrains the immediate evaluation of its body.
The checker calls `Transaction::pure` at the written `!pure` span before
freezing the scheme. The same row appears in the body judgment and the
last parameter's latent effect. Earlier applications construct functions.
The annotation imposes no extra restriction on the latent effects of
returned functions or the evaluation of arguments supplied by the caller.

```glia
let apply f x = f x
let checked f x !pure = apply f x
let writer () = perform Trace::emit 7
let make () !pure = func () -> writer ()
```

With a selected `Trace::emit` signature requiring `output`, constructing
`make ()` is pure. Calling `make () ()` performs output. So does evaluating
a writer invocation in an argument, even when the receiving function
ignores its argument. Passing the writer itself to an ignoring function is
pure. These are static judgments. A future deferred stream can likewise
separate construction from consumption.

The callback row of `checked` can remain structurally unknown. Its invocation
contributes to the body union. Equality of that union to the empty set
forces each contributor to be empty for every label, including labels
introduced later. Instantiation replays the restriction with the other
equations. `checked writer ()` therefore fails. Each direct instance has
its own substitution. A named partial application shares one substitution
across uses. A nested unused restriction still applies to a captured row.
An ordinary inferred equality with the empty set can also explain a
conflict. Only an explicit equation on the selected proof contributes a pin.

### Preserving the selected proof

The parser records whether any definition, including a local one, has an
annotation. In such files the default checker uses `join_constraint` for operations,
applications and lets. Each join records its actual ordered operands once.
An earlier unannotated binding can contribute to a later constraint through
an alias or capture. The [negative control](../../glia/frontend/src/analysis/purity_tests.rs)
matches an alias of a pure function and a writer against the same callback
parameter. Allowing identity folding changes the first mandatory absence
step from `AbsentResult` to `Equality`. Files without annotations continue
to use ordinary accumulation. Retaining all binary joins in a mixed file
can increase replay, planning and solver costs. The [opt-in construction
policy](#closed-first-order-groups-2d4a) requires a proof of isolation.

A unit, integer, reference or function literal has no evaluation join.
At the annotated body boundary, including through parentheses, the checker
gives such a leaf a physical union of two empty operands. The union is
empty under every assignment. Its distinct handle lets the explicit
equation supply the selected absence reason before propagation through
the operands. Reusing the shared constant lets fixed absence win and loses
the annotation and alias instance on a later match. No logical join, call
or operation is fabricated. A literal's delayed body keeps its own effects.

The [source oracle](../../glia/frontend/src/analysis/purity_tests.rs)
compares both planners and all five replay policies against full replay.
It compares the label, requiring occurrence, primary equality, first step,
selected pin, multiplicity and replay sites across independent transactions.
The [graph controls](../../glia/frontend/tests/pins.rs) distinguish a
joint proof from competing proofs. The two losing-arrow writer cases
select the actual `perform` span even though both writers require `output`.
This establishes neither a general indirect call trace nor runtime order.

The read-only API is unchanged. Use the existing `Definition::pure` span for the
annotation, body fact for the endpoint and correspondence for replay.
The unary checked IR returns `Unsupported` at the definition for both
local and top-level annotated forms. The M1 map rejection now has source
coverage with the selected projections.

## Contextual integer checking

The [source syntax](frontend-contract.md) permits decimal, binary, octal and
hexadecimal literals. Separate a number from a following word with whitespace.
For example, write `let x = 1 in x`. The lexer now consumes `1in` as one
invalid numeric token. This gives a precise error for suffixes such as `1u32`.

The [integer evaluator](../../glia/frontend/src/numeric/decimal.rs) parses
text as strict ASCII decimal only. A leading `+` is valid for every kind.
Only signed kinds accept `-`. Leading zeros are decimal. A misplaced sign,
separator, radix prefix, space or trailing character reports `InvalidInteger`.
A valid decimal outside the selected range reports `Overflow`. Formatting
writes canonical decimal digits to a caller-provided sink. These evaluator
operations do not register source functions in the command or shell.

The command checker and shell submission parser preserve literal signs and
magnitudes through `u64::MAX`. Larger magnitudes carry an out-of-range marker.
The standalone syntax APIs retain the original `i32` range check.
The [checker](../../glia/frontend/src/analysis/check/integer.rs) restricts
integer variables during unification and validates each literal against the
resolved kind before publishing the binding. Unconstrained integer variables
default to `i32`. The checker rejects unsigned negation, including a direct
negative zero literal. A range error points to the literal before arithmetic.

For example, `Byte::to_i32 255` checks because the argument requires `u8`.
In `let n = 255 in Byte::to_i32 n` the binding already has type `i32`.
That application fails. `Byte::of_i32 256` still returns `None` on execution.
The new literal rules do not change the five bootstrap schemes.

`Byte`, `byte` and `u8` denote the same integer leaf inside type arguments
and products. A bare uppercase name after a constructor still declares
another constructor. Write `type t { X (Byte) }` or `type t { X u8 }` for a
single constructor with a byte field. `type t { X Byte }` has two constructors.

Checking a new width does not enable its execution. The planners reject
unsupported literals and operations until typed lowering is available.

The optional [overflow diagnostic pass](../../glia/frontend/src/analysis/overflow.rs)
follows direct immutable bindings by identity. It reports operator spans
and wrapped results for constant arithmetic. It evaluates no calls. Explicit
wrapping calls therefore produce no accidental-overflow warning. The pass
charges its own work budget and does not change the checked program.
Command and shell display of these observations remains separate.

## Wrapping integer arithmetic (2d.5)

The [existing grammar](../../glia/frontend/src/grammar.lalrpop) binds
application before unary minus, then multiplication, then addition and
subtraction. The [parser](../../glia/frontend/src/parser.rs) can absorb
the innermost minus into an integer token's value. Thus `-2147483648`
is one signed literal. In `--2147483648` one negation remains. Arithmetic
wraps modulo two raised to the operand width. It adds no failure alternative or authority. The checker
does not compute a numeric value. Division and checked operations are
outside this subset.

The checker evaluates the operand syntax once in source order. It unifies
each operand with one integer type handle for the current precedence level
before checking the next operand. This also constrains flexible parameters.
In `() + missing` the first error is a type mismatch at the unit operand.
A possible escaping failure still requires static checking of the next
operand. At runtime the failure would skip that operand.

[Analysis::arithmetic](../../glia/frontend/src/analysis/arithmetic.rs)
returns an iterator for one flat infix list or run of prefix signs. It
rejects other syntax and expressions from another arena. Each step exposes
the operator and its byte span, cumulative span, operands, result judgment
and exact effect occurrence. The first operand is the original expression.
Each later step consumes the preceding result by zero-based step index.
Each binary RHS retains its original expression. Nested lists have their
own observations. Use `get` for constant-time access by absolute index
even after advancing the iterator. Traversal allocates nothing and reports
the exact remaining length. `Fact.judgment` and `Analysis::stages` retain
their existing meanings.

For `mark 1 - mark 2 * mark 3 - mark 4`, the first subtraction's RHS is
the product. The second subtraction consumes the first result and the last
call. The four calls have distinct instance IDs. Each binary step passes
the accumulator and RHS to the existing ordered join construction. Even
two physically empty operands retain a logical join. Every prefix sign
acts inside out and forwards the child's exact occurrence, including a
call or operation. Negation forwards the pinned body position to its
child. Infix operands use ordinary positions and the final binary result
receives any body constraint. The closed first-order eligibility rule
does not admit new arithmetic forms.

Each arithmetic result at one level shares its checked integer handle. The
checker reserves a contiguous interval of four-byte join indices before
visiting the first RHS. Nested expressions append their own intervals.
The iterator reads each result from the corresponding committed join,
using its original occurrence even when the physical row was simplified.
Negation needs no per-sign result storage. Both paths charge per operator.
The existing task stack bounds native recursion. Failed transactions
discard all provisional indices and facts.

The [source controls](../../glia/frontend/tests/fixtures/arithmetic.tsv)
and [observation checks](../../glia/frontend/src/analysis/arithmetic_tests.rs)
exercise both planners. The [IR boundary](../../glia/frontend/src/ir/tests.rs)
returns `Unsupported` for checked negation and infix syntax. An absorbed
sign remains an existing integer literal. The `partial` and `wrap` fixtures
check successfully. Actual values, once-only execution, stdout and runtime
failure order still require lowering and execution.

## Identity example

The [55-byte file](../../glia/frontend/tests/fixtures/identity.glia) yields
the following observations. Spans are half-open UTF-8 byte ranges. The
type variable belongs to the declaration. Each call gets a distinct
instance linked to the same binder.

| Source | Span | Inferred type | Immediate effects |
|---|---|---|---|
| `id` binder | 4..6 | ∀a. a →{} a | ∅ |
| `x` reference | 11..12 | a, bound at 7..8 | ∅ |
| `main` binder | 18..22 | unit →{} unit | ∅ |
| `id 42` | 38..43 | i32 | ∅ |
| `id ()` | 49..54 | unit | ∅ |

`Binding::allocation` counts newly allocated types, rows and equalities
over each declaration interval. Nested intervals overlap. Here `id`
allocates two types including its parameter. `main` allocates eight
including three for the discarded initializer. The shared empty row
predates both declarations. Neither allocates rows or records equalities.

## Bounds and replay

An explicit stack schedules syntax visits and continuations. The
transaction charges fact-table initialization, each task, alias group
inspection and lexical search, including equal-length name comparisons.
Graph operations share that counter. Scope search is linear in lexical
depth and repeated searches can be quadratic. On wasm32 each expression
slot uses 92 bytes (previously 116), each binding 56, each parameter
20 and each pending task 124. Each stage adds 84 bytes. These counts
exclude spare vector capacity. Parameter type and arrow allocations
charge work per parameter. Each stage has its own charged task.
Each `OperationUse` adds 76 bytes. Each parsed declaration occupies 132
bytes plus its owned strings and effect list. The checker charges each
declaration, candidate and equal-length name comparison. Duplicate checking
can visit a quadratic number of candidates. Lookup scans the selected
prelude once per occurrence. Only used signatures allocate solver rows
and intern labels. All checker vectors reserve fallibly. On failure the transaction
drops and no tentative facts escape. The file API starts
with a fresh graph. It does not implement session rollback.

With the [P3 prerequisites](parser.md#replay), run from the repository root.

```sh
cargo test --locked -p glia-frontend --test source --test source_controls --test staged --test operations --test purity --test joins --test pins --test conflict_allocation -- --nocapture
make test-glia-parser
```

### Staged application baseline at `567a094b`

The [source probes](../../tests/glia/parser/src/analysis.rs) receive actual
file bytes in ordinary P3 Cells. R selects full discovery and S calls
`analyze`. The harness checks judgments before releasing the analysis.
Work counts exclude parsing and subsequent inspection. Fuel lower bounds
include input, parsing, checking, inspection, cleanup and reporting.

| Source | Planner | Stages | Work | Visits | Type / row slots | Local / fallback | Fuel lower bound | Pages | Peak bytes requested |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|
| [Unit](../../tests/glia/conformance/m1/unit-main.glia) | Full | 0 | 27 | 5 | 3 / 1 | — | 125,467 | 17 | 10,793 |
| Unit | Guarded | 0 | 28 | 5 | 3 / 0 | 1 / 0 | 124,364 | 17 | 10,793 |
| Identity | Full | 2 | 116 | 16 | 12 / 2 | — | 207,814 | 17 | 14,515 |
| Identity | Guarded | 2 | 111 | 10 | 10 / 0 | 2 / 0 | 204,547 | 17 | 14,515 |
| Shadowing | Full | 1 | 96 | 19 | 12 / 2 | — | 190,479 | 17 | 14,089 |
| Shadowing | Guarded | 1 | 87 | 11 | 9 / 0 | 2 / 0 | 186,417 | 17 | 14,089 |
| Capture | Full | 2 | 186 | 50 | 24 / 6 | — | 229,569 | 17 | 15,521 |
| Capture | Guarded | 2 | 155 | 25 | 16 / 3 | 2 / 1 | 219,927 | 17 | 15,521 |
| [Merged call](../../glia/frontend/tests/fixtures/merged-call.glia) | Full | 4 | 417 | 95 | 51 / 7 | — | 349,871 | 17 | 20,252 |
| Merged call | Guarded | 4 | 385 | 70 | 42 / 4 | 3 / 1 | 339,920 | 17 | 20,252 |
| [Apply](../../glia/frontend/tests/fixtures/apply.glia) | Full | 5 | 417 | 74 | 40 / 9 | — | 344,233 | 17 | 19,825 |
| Apply | Guarded | 5 | 392 | 55 | 34 / 6 | 2 / 1 | 336,845 | 17 | 19,825 |
| [Explicit](../../glia/frontend/tests/fixtures/eta.glia) | Full | 4 | 261 | 63 | 34 / 3 | — | 287,566 | 17 | 18,430 |
| Explicit | Guarded | 4 | 204 | 19 | 19 / 0 | 3 / 0 | 268,720 | 17 | 18,430 |
| [Nested](../../glia/frontend/tests/fixtures/nested.glia) | Full | 7 | 359 | 86 | 38 / 18 | — | 332,321 | 17 | 20,182 |
| Nested | Guarded | 7 | 289 | 36 | 23 / 8 | 2 / 0 | 314,607 | 17 | 20,182 |
| Wide 64 | Full | 64 | 1,059 | 5 | 195 / 1 | — | 936,002 | 18 | 63,687 |
| Wide 64 | Guarded | 64 | 1,124 | 5 | 195 / 0 | 1 / 0 | 937,908 | 18 | 63,687 |
| Wide 256 | Full | 256 | 4,131 | 5 | 771 / 1 | — | 3,245,668 | 21 | 224,583 |
| Wide 256 | Guarded | 256 | 4,388 | 5 | 771 / 0 | 1 / 0 | 3,254,903 | 21 | 224,583 |

Apply retains five stages (420 bytes), including the call inside the
helper. Two declarations use local planning. The two callback equations
in `main` force full discovery there. The three guard attempts cost four
units in total and the fallback cost 79. The [bound partial
control](../../glia/frontend/tests/fixtures/weak.glia) rejects the second
use after 111 units with either planner. Failed analyses publish no stages.

Wide applies one literal to 64 or 256 unit arguments. The stage records
occupy 5,376 or 21,504 bytes. The guard inspects the argument merges even
though the file contains only `main`. At 256 arguments the guard costs
258 units and saves one row slot. This workload pays more for guarded
planning than for full discovery.

In `let pass f = let call x = f x in call ()`,
checking `f x` refines an older variable to an arrow containing a local
type. The guard charged seven units across three attempts. Full discovery
for the inner declaration cost another 21. The callback and both functions
retain the same unknown latent effect. The unit fixture shows that the
guard can add work on a small declaration.

[Native tests](../../glia/frontend/tests/source.rs) check occurrence identity,
source isolation, the entry type, empty rows and deep syntax. The
[scope controls](../../glia/frontend/tests/source_controls.rs) include
shadowing, weak aliases, late capture and errors in unused initializers.
The [fault sweep](../../glia/frontend/tests/conflict_allocation.rs)
exercised 97 post-parse allocation failures and 658 work cutoffs across
identity, higher-order application and capture. Every retry succeeded
with exactly the original successful allowance.

The [merged call checks](../../glia/frontend/tests/fixtures/merged_call.rs)
verify that passing `g` to `apply` changes the representative. The later
`g ()` retains its own instance ID and the original empty latent row.
The native variable control checks the fallback when the losing node
still stores a variable.

The [staging tests](../../glia/frontend/tests/staged.rs) exercise
parameter shadowing, captured variables, shared and independent callback
rows, indirect calls and error order under both planners. The native stack
control checks 2,048 arguments and 2,048 nested literals on a 128 KiB stack.

The ordinary suite ran 188 cases, including 36 source cases. Compared with
`8ce9fea5`, the 20 existing source cases retained their outcomes, work,
planning counters and pages. Peak requested memory changed by −136 to
+208 bytes. Fuel lower bounds increased by 1.54% to 2.75%.

The [measurement replay](../../tests/glia/measure.py) retained all 98 graph
pairs. Outcomes, failure locations, counters, work and requested memory
matched `8ce9fea5`. Mode J on `unary1024` used 35 pages instead of 34.
All other page counts matched. Fuel lower bounds changed by −1.14% to
+0.08%. The shared test component grew from 346,358 to 365,182 bytes.
The component includes the probe code. These cross-build measurements
cannot isolate inference costs or establish production qualification.

### Operation measurements (2d.3)

Run `python3 tests/glia/measure.py` for the paired graph replay.
The ordinary suite ran 216 cases, including 64 source cases. K selects
full planning and L uses the default planner. The 28 new cases send
the fixture identifier, prelude and command bytes in one request. Both
planners produced the expected judgments or rejections on all 14 inputs.
The [guest assertions](../../tests/glia/parser/src/analysis.rs) also check
the requiring operation in a conflict between two callback types.

Each pair below lists full then guarded planning. The two planners used
the same pages and peak requested bytes for each row in the table.
Fallback counts refer to guarded planning.

| Source | Work | Planning visits | Fallbacks | Fuel lower bound | Pages | Peak bytes requested |
|---|---:|---:|---:|---:|---:|---:|
| Nested operations | 110 / 110 | 11 / 8 | 0 | 319,226 / 319,082 | 17 | 14,165 |
| Typed failures | 131 / 132 | 11 / 8 | 0 | 328,212 / 328,106 | 17 | 14,714 |
| Callbacks | 639 / 569 | 127 / 77 | 1 | 594,299 / 574,954 | 18 | 27,621 |
| Grouped partial | 272 / 250 | 37 / 18 | 0 | 439,493 / 433,173 | 18 | 20,522 |
| Returned function | 222 / 199 | 37 / 18 | 0 | 392,604 / 386,235 | 17 | 18,499 |
| Operand order | 462 / 383 | 82 / 25 | 0 | 560,662 / 537,531 | 18 | 28,224 |
| Second-stage right writer | 981 / 693 | 338 / 135 | 1 | 742,555 / 665,851 | 18 | 31,771 |

On nested typed operations, the native fault sweep failed each of 32
post-parse allocations per planner. It also checked 170 guarded and 203
full work cutoffs. Every retry used the exact successful allowance and
rejected stale binding and declaration IDs.

Compared with `567a094b`, all 98 graph pairs preserved outcomes, failure
locations, counters, work and requested memory. The five expansion graphs
and both private depths completed under the default policy. Graph fuel
lower bounds decreased by less than 0.34%. Only `unary512` in mode J
changed pages, from 25 to 26.

The 36 earlier source cases preserved outcomes, work, planning counters,
stage counts and peak requested bytes. The merged-call control used 18
pages instead of 17 under both planners. Other page counts matched.
Source fuel lower bounds increased by 0.02% to 0.39%. The shared test
component grew from 365,182 to 394,537 bytes, including new guest
assertions. These measurements do not isolate the cost of the checker.
Production qualification remains open for integrated source inference,
diagnostic rendering and end-to-end P3 execution.

### Purity measurements (2d.4)

One invocation of `python3 tests/glia/measure.py` ran 286 ordinary Cell
cases, including 134 source cases. The [35 additional commands](../../glia/frontend/tests/fixtures/purity_cases.rs)
produced 12 successes and 23 expected conflicts per planner. Three conflicts
selected no explicit pin. The native oracle also tests two jointly necessary
captured restrictions. Removing either permits a solution. Using the same
constrained callback twice selects one pin with `multiple == false`.

The table lists full then guarded planning. A single value applies to
both. Work covers inference through commit or failure. Fuel and peak
requested bytes include the probe and result checks. No failed analysis
publishes stage or planning tables.

| Source | Verdict | Work | Fuel lower bound | Pages | Peak bytes requested |
|---|---|---:|---:|---:|---:|
| Unannotated unit body | Accept | 104 / 94 | 305,278 / 300,348 | 17 | 13,225 / 13,221 |
| Annotated unit body | Accept | 175 / 164 | 316,017 / 312,542 | 17 | 13,408 / 13,402 |
| Alias matched with writer | Reject output | 1,212 / 860 | 766,700 / 678,171 | 18 | 29,993 |
| Ignored callback | Accept | 811 / 795 | 587,183 / 581,966 | 18 | 24,615 |
| Returned writer called outside pin | Accept | 1,031 / 938 | 695,965 / 672,295 | 18 | 28,141 |
| Read supplied to partial | Accept | 397 / 400 | 452,249 / 452,600 | 18 | 18,528 |
| Read supplied inside pinned caller | Reject input | 389 / 391 | 420,212 / 420,442 | 18 | 19,971 |
| Independent polymorphic uses | Accept | 1,492 / 1,399 | 849,674 / 823,765 | 18 | 33,680 |
| Wrapped writer through helper | Reject output | 1,221 / 1,128 | 740,837 / 716,911 | 18 | 32,218 |
| Monomorphic partial reused | Reject output | 1,316 / 1,223 | 829,848 / 806,575 | 18 | 34,894 |

The two unit files differ by the annotation. It adds one union row and
the pin's fixed empty row, one equality and no logical join. Guarded
planning falls back once because the declaration records an equality.
To isolate the endpoint, the [alias test](../../glia/frontend/tests/joins.rs)
keeps the pin in every variant. Through one instantiation the shared
constant uses three rows and 33 work units. The physical binary union
uses five rows and 94 units. Each additional row occupies 28 bytes on
wasm32 before capacity and solver scratch. The logical binary join uses
five rows and 95 units. Only the two binary variants preserve the selected
pin and replay site. The checker uses the physical union for the leaf.

The [allocation sweep](../../glia/frontend/tests/conflict_allocation.rs)
covers every post-parse allocation and every smaller work allowance.
Successful partial application used 40 allocations per planner and
459 / 461 work units. Rejection used 56 allocations and 714 / 622 units.
Six cutoffs per planner retained a conflict with truncated optional
evidence. Exact-budget retries recovered the original outcome.

Compared with the integrated 2d.3 run at `586f189d`, the 98 graph pairs
preserved outcomes, failure locations, counters, work and requested memory.
All five expansion controls and both private depths completed in mode J.
Graph fuel lower bounds rose by less than 0.111%. All eight `private12`
modes and `private24` modes A and C used one additional page.
The 64 existing source cases preserved outcomes, work, stage counts,
planning counters and peak requested bytes. The apply, eta, nested and
returned-operation controls used 18 pages in place of 17 under both
planners. All other page counts matched. Source fuel lower bounds rose
by 0.035% to 2.26%. The shared component grew from 394,537 to 418,393
bytes, including the guest assertions. These comparisons do not isolate
production code size or fuel. Production qualification remains open for
representative source workloads, diagnostic rendering and end-to-end P3
execution. Full-scan fallback can still cost quadratic work. Revisit
seeded discovery if fallback dominates representative workloads.

### Cost of unrelated annotations

A separate native source control exposes a limit of the file-wide rule.
Start with `let f0 x = x`. Append `let f1 x = f0 x` and so on through
`fN`, with one definition per line. End with `let main () = ()` or
`let main () !pure = ()`. The entry never references the chain. Check
with `analyze_with_planning` and 2,097,152 work units.

Each wrapper contributes two logical joins. Ordinary accumulation folds
them to the shared empty row. With the annotation, wrapper i replays
the previous binary expression and contributes two more rows, allocating
2i rows. Summing the disjoint top-level allocation intervals gives
N(N + 1) + 2 rows including the annotated entry, excluding the initial
shared constant. The following measurements use guarded planning.

| Wrappers | Annotation | Rows in definitions | Work | Native peak requested bytes |
|---:|---|---:|---:|---:|
| 128 | Absent | 0 | 6,851 | 468,526 |
| 128 | Present | 16,514 | 124,302 | 2,893,190 |
| 255 | Present | 65,282 | 474,314 | 5,593,588 |
| 256 | Absent | 0 | 13,763 | 935,726 |
| 256 | Present | `RowLimit` | 405,385 | 5,634,942 |

Full planning exhausted the same work allowance at 255 and 256 wrappers
with the annotation. Native peak includes parsing and inference, excluding
the source buffer. These are resource failures without a semantic verdict.
This chain differs from the independent unary graph control. Reducing the
cost requires proving where binary paths can be omitted without changing
the selected evidence. Limiting retention to the immediate annotated body
alone fails the earlier-writer control.

## Closed first-order groups (2d.4a)

Use `analysis::analyze_with_retention` with the source, revision, optional
prelude, work allowance, planner and `Retention::ClosedFirstOrder`.
`Retention::Conservative` selects the preceding file-wide rule. All older
entry points keep that rule. Both choices skip discovery in unannotated
files and use ordinary accumulation there. `Analysis::retention_work()`
reports the charge for classifying a checked command, including declines.

### Eligibility and proof

The [classifier](../../glia/frontend/src/analysis/retention.rs) runs
before the first definition in a complete command. The source checker
starts a fresh graph. After commit, consumers have read-only access.
An open environment, implicit value imports or future constraints from
another phrase would invalidate this closed-world assumption. Keep
conservative construction at those boundaries.

1. Partition top-level definitions by possible uses. Scan every arena
   occurrence, even inside a rejected body or an unused definition.
   Require disjoint top-level spans and complete containment of the
   occurrence stream. Uncertain coverage disables folding for the file.
2. Connect each name to every possible top-level provider. The temporary
   sorted table uses the first eight identifier bytes with zero padding.
   Merge equal keys and remember whether any provider has an annotation.
   Equal spellings always have equal keys. Collisions, duplicates, local
   names and shadowing can add edges. They cannot hide a real dependence.
   An edge in either direction connects both definitions for this proof.
   The classifier never resolves a reference. `Checker::lookup` resolves
   unqualified names in lexical scope. `Tables::qualified` resolves
   qualified ordinary names against the selected external declarations.
   A qualified name blocks first-order eligibility even if its member
   matches a local provider. A possible earlier provider cannot make a
   forward or missing reference valid.
3. Require a single explicit parameter in each definition in the final
   component. Its body can use unit, an integer, its own named parameter,
   parentheses or an application of an unqualified bare name to one
   admitted expression. The callee must differ from the parameter and
   have a possible earlier provider. A call through a parameter, a
   first-class use, alias, local definition, function literal, operation,
   grouped application or other unsupported shape blocks the component.
   A reference to a possibly annotated provider also blocks it. An
   annotated caller can therefore only terminate a group. Keep its entire
   body binary, including nested applications and the existing leaf rule.
4. In eligible **unannotated** definitions, call `Transaction::join` only
   when both operands have the shared empty handle. Pass both original
   operands, including call identities, and the original site. All other
   joins in an annotated file use `join_constraint`.

**Later unification.** Induct over the sequential definitions and their
admitted expressions. The only data entering a body are scalar literals
and the current parameter. Each provider is immediately applied to one
such expression. Its argument and result can contain unit, i32 or data
variables. Each successful match specializes data or identifies variables.
No match supplies a function to a parameter or equates two arrows.
Even a polymorphic identity has no higher-order use in a certified
component. A later alias, capture or callback connects its enclosing
definition to the provider and blocks folding before checking starts.
This matters because identifying two latent handles could otherwise
remove an equality and its declaration-to-use correspondence.

**Joint solutions and diagnostics.** For any label, empty union empty
has exactly one value. Extend a folded solution by assigning empty to
every omitted union, including replayed descendants. Project in the
other direction by deleting those rows. No annotated provider is replayed
in the component. Each terminal pin still has its own binary endpoint,
fixed anchor and equation. Ordered logical joins, instances, bindings and
obligation ordinals survive. Physical row slots and identity flags can
change.

The only shared effect handle with the rest of the graph is the fixed
empty row. The [solver](../../glia/frontend/src/types/effects.rs) seeds
fixed absence before processing watchers. First-reason selection means
that a private event cannot re-enqueue that seed or replace its reason.
Removing private events preserves the relative seed order, newest-first
watcher order and LIFO processing of all remaining events. There is no
positive operation inside an eligible component. The selected operation,
equality, prior and current evidence, pin and multiplicity outside the
component therefore remain the same.

**Replay bounds.** Unannotated eligible plans have no equalities, so
the [planner](../../glia/frontend/src/types/schemes.rs) skips reductions.
In a terminal annotated plan all local unions lead to the exposed arrow.
Factoring cannot remove them. Projection declines the pin. The fixed
anchor excludes covering, and the single equation excludes endpoint
reduction. Neither construction consumes omission or summary capacity
for the group. Other plans can shift in storage without changing their
relative slots or eligibility. Exhausting a resource still gives no
semantic verdict.

### Charging and validation

For D definitions the classifier prepays one entry charge plus D times
seven units and one logarithmic sort charge per definition. The seven
cover three scratch slots and four linear passes. The sort charge per
definition is one plus floor(log2(max(1, D))). Sorting uses fixed-width
keys and indices. Each lookup pays for the prefix bytes and a logarithmic
search. The grammar walk charges visited expressions and identifier bytes
for parameter comparisons. The arena scan charges every occurrence.
Each partition root walk charges each visited entry. Union by size bounds
the depth. With R names and S syntax nodes plus inspected identifier bytes,
work is O(S + (D + R) log(D + 1)). No decline refunds work.

Three fallible reservations cover at most D providers, D group records
and D decisions. Their wasm32 element sizes are 16, 12 and 1 bytes.
Only the decision vector survives classification, until the command
finishes. No global index or persistent proof table is required. Allocation
and work failures abort the transaction. The post-parse sweeps exclude
the existing [parser hard OOM limitation](parser.md).

The [differential tests](../../glia/frontend/src/analysis/retention_tests.rs)
compare 91 source cases under two planners and five replay policies.
For paired conflicts they translate transaction-local handles through
the same expression and binder occurrences and compare the entire record.
Successful comparisons include ordered join sources, resolved type sharing,
effect leaves, nested instances, substitutions and equality correspondence.
The earlier-writer control still changes the first reason if ordinary
folding is forced. The staggered competing proof still selects `h`.
Separate tests exercise unresolved names, prefix collisions, mismatches,
and the unary IR's `Unsupported` result for annotated definitions.

The [fault suite](../../glia/frontend/src/analysis/retention_faults.rs)
uses the same graph for a failed attempt and its exact-budget retry.
It covers an eligible chain, a late alias and a separate conflicting
writer. The sweep exercised 1,407 post-parse allocation positions and
17,045 lower allowances. Sixty truncated conflicts retained mandatory
evidence. All 18,452 retries matched the expected outcome.

### Measurements and recommendation (2d.4a)

With the [P3 prerequisites](parser.md#replay), run both commands from the
repository root.

```sh
python3 tests/glia/measure.py
python3 tests/glia/measure_retention.py
```

The [retention replay](../../tests/glia/measure_retention.py) compares
56 native records with fresh ordinary Cells. V and W use guarded planning.
M and N repeat the disconnected 256-wrapper case with full planning.
V and M select conservative construction. W and N select closed first-order
groups. Each pair uses identical [source bytes](../../tests/glia/retention_cases.rs).
Work includes eligibility and excludes parsing. Requested peaks include
parsing and checking. The guest also holds its request. Fuel is a lower
bound including guest I/O. Failed analyses report total work up to failure
and leave graph counters blank.

The entry in this table is the disconnected annotated unit definition.
V uses N(N + 1) + 3 rows including the shared empty constant. W uses
three rows at every depth and retains 2N ordered joins.

| N | V work or limit | W work | W eligibility | W native peak bytes | W Cell peak bytes | W pages | W fuel |
|---:|---:|---:|---:|---:|---:|---:|---:|
| 8 | 1,156 | 1,117 | 433 | 30,722 | 30,933 | 18 | 584,400 |
| 64 | 33,522 | 8,829 | 4,171 | 235,063 | 183,415 | 20 | 3,391,765 |
| 128 | 124,302 | 18,189 | 8,959 | 468,656 | 357,801 | 23 | 6,601,059 |
| 255 | 474,314 | 37,627 | 19,253 | 886,661 | 675,982 | 29 | 13,000,794 |
| 256 | RowLimit | 37,776 | 19,330 | 935,984 | 706,857 | 30 | 13,051,085 |
| 512 | RowLimit | 77,971 | 41,093 | 1,870,640 | 1,404,969 | 42 | 25,970,665 |

At 128, V reached 16,515 rows, 2,893,190 native peak bytes, 1,804,495
guest peak bytes, 48 pages and 38,421,226 fuel. W reduced planning visits
from 18,709 to 2,197 and replay work from 49,534 to 766. At 256 with
full planning, M exhausted 2,097,152 work units. N completed at 627,087.

At 512 without an annotation both policies used 27,587 work, zero
eligibility work, one row and 42 pages. W used 20,419,604 fuel, four
more than V. Connecting the annotated entry to the last wrapper instead
kept both terminal joins binary. W used four rows, 78,051 work, 44 pages
and 25,991,596 fuel. V exhausted rows.

An alias, shared capture or higher-order call blocked the chain. At 128
the extra work equaled the eligibility charge of 9,026, 9,030 or 9,049
respectively. Both choices hit the row limit at 512 in all three families.
In a library of 256 independent identity functions and 256 annotated
callers, the 256 explicit equations still forced 256 planner fallbacks.
No joins folded. Work rose from 987,438 to 1,018,402. Fuel rose from
256,298,248 to 258,503,891 with 37 pages for each. Both policies hit the
work limit at 512 pairs.

The retention run also checks the 35 existing purity cases under both
planners in modes X and Y. Both reuse the K and L source assertions.
All 70 outcomes and stage counts matched. In this build, 64 cases used
more work, by up to 30.82%. Fuel rose by up to 4.32%. Page counts
matched. The guarded ignore-callback case rose from 795 to 959 work.

Relative to the integrated 2d.4 probe, the standard replay preserved
all 98 graph outcomes, failure locations, logical and physical counts,
work, requested memory and pages. Graph fuel changed by less than 0.15%.
All 134 source records preserved outcomes, stages, work, planning counters
and peak requested memory. Source fuel changed by less than 0.21%.
The operation conflict used 18 pages in place of 17 under both planners.
The shared probe grew from 418,402 to 430,784 bytes, including new test
modes. These measurements do not isolate production code size.

**Keep the policy opt-in.** It removes a quadratic dependency in closed
wrapper chains. The scan costs work even when no join can fold. Reconsider
the default if representative annotated programs show enough such chains
to justify the extra work on short commands and independent declarations.
The shared-capture and higher-order limits, quadratic planning fallback
and end-to-end execution qualification remain open.

See [retention strategy and library measurements](retention-measurements.md)
for the automatic selection experiment, the 512-pair planner fallback
breakdown and the decision criteria for R3 qualification.

## Arithmetic measurements (2d.5)

With the [P3 prerequisites](parser.md#replay), run
`cargo test --locked -p glia-frontend --test arithmetic -- --nocapture`
and `python3 tests/glia/measure.py`. The latter runs the ordinary Cell
probe. To see the individual source rows directly, use
`make test-glia-parser` and inspect `source-arith-` rows. K selects full
planning and L selects the default. The native test checks both retention
policies. Run `python3 tests/glia/measure_retention.py` for the separate
retention controls.

[The 41 inputs](../../glia/frontend/tests/fixtures/arithmetic_cases.rs)
combine 33 arithmetic cases, five existing command fixtures and three
flat sums. All 82 conservative native and ordinary P3 Cell pairs matched
on outcome and charged work. The table shows default planning. Native
peak includes parsing and analysis, excluding the source buffer. Cell
peak includes the input. Fuel lower bounds include the probe assertions.
The sum starts at zero and appends N additions of one.

| Input | Work | Native peak bytes | Cell peak bytes | Pages | Cell fuel |
|---|---:|---:|---:|---:|---:|
| Four ordered calls | 313 | 17,665 | 21,165 | 18 | 436,693 |
| Input, typed failure and suspension | 231 | 11,553 | 16,595 | 18 | 364,198 |
| Rejected pinned callback | 642 | 22,027 | 24,307 | 18 | 507,787 |
| Partial application | 439 | 27,110 | 27,783 | 18 | 547,217 |
| Wrapping boundaries | 297 | 18,482 | 21,089 | 18 | 437,580 |
| Sum 64 | 836 | 53,305 | 51,889 | 18 | 852,194 |
| Sum 512 | 6,212 | 391,993 | 335,026 | 23 | 4,827,065 |
| Sum 4,096 | 49,220 | 3,101,497 | 2,600,115 | 63 | 36,523,824 |

The [fault sweep](../../glia/frontend/src/analysis/retention_faults.rs)
exercised 1,182 post-parse allocation positions and 16,612 work cutoffs
under two planners and five replay policies. All 17,794 exact-budget
retries matched. Ninety truncated conflicts retained the mandatory
evidence. The deep control combined 2,048 signs and 2,048 nested binary
operations on a 256 KiB native stack.

Compared with the integrated 2d.4a build at `c29e24b8`, the 98 graph pairs,
56 retention pairs, 134 historical source cases and 70 selective purity
cases preserved outcomes, counters, charged work and requested bytes.
Two graph, five retention, 16 source and ten selective purity cases grew
by one page each. Fuel lower bounds rose by 0.13% to 0.51% across those
sets. The shared probe grew from 431,101 to 448,352 bytes, including new
test code. The comparison does not isolate production code size or qualify
end-to-end compiler resources. Parser hard OOM remains open.

## Product qualification (2d.6a.2)

The [64 source cases](../../glia/frontend/tests/fixtures/pairs.tsv)
include 42 accepted commands, 16 mismatches, four explicit purity conflicts
and two infinite types. Both planners, both retention policies and all five
replay policies agreed with full conservative replay. The comparison covers
resolved type sharing, ordered joins, latent rows, substitutions, nested
uses and conflict evidence with transaction-local IDs mapped by use site.

The [observation tests](../../glia/frontend/src/analysis/pair_tests.rs)
check foreign arenas, allocation-free access, weak identities, typed failure,
suspension, shadowing, repeated equal-row calls and checked IR rejection.
A right-field mismatch poisons the transaction and retries at the original
cost. The [post-parse sweeps](../../glia/frontend/src/analysis/retention_faults.rs)
exercised 1,259 allocation refusals and 18,258 work cutoffs with exact
retries. In 80 cases optional evidence was truncated while the required
conflict record remained available. Parser hard OOM remains open.

Run `cargo test --locked -p glia-frontend --test source_pairs -- --nocapture`
and `python3 tests/glia/measure.py` with the [probe prerequisites](parser.md).
Run `python3 tests/glia/measure_retention.py` for the separate retention
controls. The ordinary Cell and native runs agreed on all 136 verdicts
and charged work totals under conservative retention. Each planner checked
64 cases and four generated shapes. The table shows guarded planning.

| Case | Work | Joins | Rows | Native peak bytes | Cell peak bytes | Pages | Fuel lower bound |
|---|---:|---:|---:|---:|---:|---:|---:|
| Mixed i32 and unit | 82 | 2 | 0 | 7,871 | 13,672 | 18 | 283,999 |
| Ordered calls | 197 | 8 | 1 | 13,257 | 17,591 | 18 | 375,386 |
| Typed failure and suspension | 145 | 4 | 3 | 9,456 | 14,938 | 18 | 318,726 |
| Captured weak field | 937 | 28 | 4 | 48,838 | 45,666 | 18 | 828,007 |
| Right depth 64 | 1,216 | 65 | 0 | 105,657 | 87,094 | 19 | 1,304,398 |
| Right depth 512 | 9,280 | 513 | 0 | 818,873 | 621,559 | 29 | 8,368,546 |
| Right depth 4,096 | 73,792 | 4,097 | 0 | 6,524,601 | 4,897,272 | 109 | 64,728,285 |
| Balanced, 1,024 leaves | 18,478 | 1,024 | 0 | 1,021,275 | 862,012 | 32 | 14,936,311 |

Joins count logical occurrences across the command. Rows sum disjoint
top-level physical allocations, excluding the shared empty row. Peaks
measure requested bytes. Cell fuel includes parsing and observation checks.
These right-nested literal controls used `18 × depth + 64` work units.
That observation does not bound repeated instantiation or capture fallback.

Compared with the integrated graph checkpoint at `62a3c87d`, 493 historical
Cell cases retained their outcomes and peak requested bytes. The 98 graph
and 56 retention comparisons preserved work and counters. Across the 493,
29 grew by one page and fuel lower bounds changed by −0.26% to +0.42%.
Two additional controls check `let main () = (1, 2)` under both planners.
They now report a unit-result mismatch after checking the product.
Each went from 7 to 17 work units and 9,764 to 10,164 peak requested
bytes. Both stayed at 17 pages and used 6,521 additional fuel units
on the lower-bound measure.

The shared probe grew from 451,241 to 462,338 bytes including test code.
The production frontend Cell grew from 292,056 to 293,079 bytes.
The command driver and assembler sizes stayed unchanged. These measurements
do not qualify execution of product programs or end-to-end production costs.

## Projection qualification (2d.6b)

The [matrix](../../glia/frontend/tests/fixtures/projection_cases.rs) combines
34 [focused cases](../../glia/frontend/tests/fixtures/projections.tsv) and
three original M1 files. It yields 20 accepts, seven type mismatches,
seven effect conflicts, two unsupported references and one unresolved
operation. Four additional controls vary unused declarations. For each
inventory order the [differential tests](../../glia/frontend/src/analysis/retention_tests.rs)
compare both planners, both retention policies and all five replay policies
with full conservative replay. The comparison includes occurrence order,
resolved sharing, nested correspondence and conflict records.

The [map checks](../../glia/frontend/src/analysis/projection_tests.rs)
show why one callback imposes equal component types. Both invocations
share the same argument type, result type and latent row. Independent
callbacks accept mixed inputs. Pure map satisfies the pin on `compute`.
The printing transform checks successfully. Constraining its `compute`
judgment in a separate trial exposes the writer inside `tap`.

In [the rejection fixture](../../tests/glia/conformance/m1/reject-transitive-output.glia)
the selected pin is `196..201` in `compute`. The required writer is
`153..176` in `tap`. The full trace includes the callback argument
equality at `217..220`, the second callback application and the enclosing
map call. The other writer in `main` contributes no selected evidence.
This is one static proof. Both callback applications remain in the
checked graph before rollback. Execution order and stdout require lowering
and execution.

The checker charges inventory validation and storage, scheme setup,
lookup attempts, compared bytes, instantiation and application. The
registry reserves at most two entries. Existing graph limits still apply.
Across both planners and all five replay policies the post-parse fault
sweep exercised 1,314 allocation refusals and 19,891 work cutoffs under
selective retention. Exact-budget retries passed. Optional evidence
truncated in 110 trials without losing mandatory conflict evidence.
This sweep excludes parser hard OOM.

Run `cargo test --locked -p glia-frontend --test source_projections -- --nocapture`
and `python3 tests/glia/measure.py` with the [probe prerequisites](parser.md).
Run `python3 tests/glia/measure_retention.py` for the separate retention
controls. All 164 new ordinary Cell runs matched native verdicts and
charged work. The table uses guarded planning and conservative retention.
Peaks count requested bytes. Cell fuel includes parsing and observations.

| Command | Work | Native peak bytes | Cell peak bytes | Pages | Fuel lower bound |
|---|---:|---:|---:|---:|---:|
| Unit, empty inventory | 47 | 7,479 | 12,185 | 18 | 246,640 |
| Unit, unused first | 75 | 7,479 | 12,271 | 18 | 259,212 |
| Unit, unused second | 75 | 7,479 | 12,271 | 18 | 259,285 |
| Unit, both unused | 103 | 7,479 | 13,098 | 18 | 269,943 |
| Direct first | 172 | 11,322 | 16,778 | 18 | 328,007 |
| Alias chain | 293 | 21,022 | 24,183 | 18 | 434,684 |
| Ordered writers | 305 | 16,203 | 20,432 | 18 | 429,222 |
| M1 pure map | 2,715 | 48,463 | 43,910 | 18 | 1,257,605 |
| M1 printing transform | 1,651 | 52,471 | 48,065 | 18 | 1,020,868 |
| M1 transitive rejection | 2,307 | 56,038 | 48,551 | 18 | 1,163,350 |

The unit controls use equal input envelope sizes. Retained native bytes
grew from 4,137 to 5,321 with two unused declarations.
Peak requested bytes stayed unchanged on the native run. The measurements
exclude downstream IR scratch.

With the production frontend profile, [the unused-prefix test](../../glia/frontend/tests/source_projections.rs)
emitted identical core WAT across all four selections for unit main and
a source alias used at two types. Under both planners, two unused slots
added four work units to `core_wat` (126 to 130 and 465 to 469).
Neither program references a projection.

At `6794efc3`, all 631 historical Cell cases from `9f4a2ae4` preserved
outcomes and peak requested bytes. The 98 graph and 56 retention
comparisons preserved work and counters. Forty-six cases used one more
page. Fuel lower bounds changed by −0.67% to +0.50%. The shared probe
including tests grew from 462,181 to 479,602 bytes. The production
frontend Cell grew from 296,915 to 297,614 bytes. Connecting the guard
at `0fe9ea01` brought the frontend to 297,766 bytes with the same empty
prelude. All 795 ordinary probe cases preserved outcomes, peak requested
memory, pages and fuel lower bounds relative to `6794efc3`. These
measurements do not qualify production execution of products or projections.

## Ordinary declaration qualification (2d.7)

Run `cargo test --locked -p glia-frontend -- --include-ignored --nocapture`.
For the ordinary P3 replay, follow the [probe prerequisites](parser.md)
and run `python3 tests/glia/measure.py` and
`python3 tests/glia/measure_retention.py`. The source probes run inside
the ordinary Cell tests. The scripts report graph and retention comparisons
separately. Use the Cell test log for the source counters.

The [focused matrix](../../glia/frontend/tests/fixtures/ordinary.tsv)
has 41 accepted commands, 12 mismatches, 14 effect conflicts, three
unsupported references, one unresolved operation and one literal error.
The [original M1 sources](../../tests/glia/conformance/m1) have ten
accepted commands, five semantic rejections and one syntax error.
The byte echo also appears as E13 in the focused matrix. Both runs use
the original bytes. Without fold, the checker still returns `Unsupported`
at bytes 16..28.

[Native tests](../../glia/frontend/src/analysis/ordinary_tests.rs) visit
all 326 ordered subsets under each planner. They reject foreign and
rolled-back IDs and inspect the registry under allocation refusal.
The [replay oracle](../../glia/frontend/src/analysis/retention_tests.rs)
compares all five replay policies, both planners and both retention
policies with full conservative replay, including conflict evidence.
Parse failures stop before replay. The post-parse fault sweep covered
1,444 allocation positions and 25,779 work cutoffs. All 27,223 exact
retries matched. Sixty allocation failures truncated optional evidence
while preserving mandatory evidence. Parser hard OOM remains open.

For E01, probes of the committed relation admit exactly the expected
cumulative rows for the fallback, callback construction and final call.
Removing each expected label in turn or adding a fresh label conflicts.
E06 retains fallback effects in the partial initializer only. E07 retains
the returned function's latent effect. Echo has three stages. The first
two are immediately empty. The third includes input, output, suspension
and both typed failures. Only output, suspension and `fail(WriteError)`
come from its callback. These are static judgments.

### Costs of unused declarations

R06 is unit main. R13 has a source-local polymorphic alias. Both use an
empty operation prelude and equal-sized envelopes within each control.
The table reports full and guarded work, guarded native peak and retained
requested bytes, and guarded ordinary Cell measurements. Retention is
conservative. No inventory control triggered planner fallback.

| Command | Selection | Work full / guarded | Native peak / retained | Cell peak | Pages | Fuel lower bound |
|---|---|---:|---:|---:|---:|---:|
| R06 | Empty | 27 / 28 | 3,828 / 2,596 | 10,815 | 17 | 130,411 |
| R06 | Both projections | 131 / 84 | 5,060 / 3,780 | 12,082 | 18 | 153,975 |
| R06 | Of and fold | 166 / 105 | 5,092 / 3,812 | 12,047 | 18 | 161,923 |
| R06 | To and first | 114 / 77 | 5,060 / 3,780 | 12,082 | 18 | 151,580 |
| R06 | All five | 447 / 188 | 7,452 / 6,172 | 14,135 | 18 | 190,986 |
| R13 | Empty | 149 / 122 | 8,521 / 6,873 | 14,483 | 18 | 221,995 |
| R13 | Both projections | 285 / 178 | 10,129 / 8,281 | 16,283 | 18 | 245,245 |
| R13 | Of and fold | 334 / 199 | 9,945 / 8,313 | 15,843 | 18 | 254,122 |
| R13 | To and first | 263 / 171 | 10,129 / 8,281 | 16,283 | 18 | 243,406 |
| R13 | All five | 658 / 282 | 15,057 / 12,337 | 20,715 | 18 | 282,327 |

Installing all five adds 22 type nodes and one flexible row, without
adding equalities or joins. The checker pays for every selected scheme
(Full/Guarded check work rises from 27/28 to 448/188 on R06 and from 149/122
to 659/282 on R13, matching the table). With corrected lowerer and emitter
accounting, unused ordinary declarations have zero per-declaration cost in the
shared IR, planner and emitter: across 0, 2, 3 and 5 declarations both planners
keep checked IR work 7/47, plan work 24/132, requested plan bytes 2,224/5,044,
peak pending 1/3, emitter work 215/514 and minimum emitter scratch 16/48 bytes
for R06/R13, with WAT sizes 98/211 bytes. Fixed lowering totals are 246 and 693
work units. Alias membership and context bindings use indexed lookups with
charged storage; type traversal worklists charge their pushes and storage. The [focused frontend tests](../../glia/frontend/src/ir/tests.rs)
check contract validation, ordinary alias identity, exact planner/emitter
limits, malformed plans and control markers, unused-declaration cost
stability, work and allocation retry, read isolation and deterministic WAT
across planners and revisions. Only the 512-slot stress control uses
synthetic roots.

The 72 focused cases, eight additional inventory controls and 16 original
M1 files ran under both planners and both retention policies. All 384
ordinary Cell verdicts and charged work totals matched native results.
Guarded conservative echo used 438 units, 55 planning visits, one fallback,
18,922 peak requested bytes, 18 pages and 395,420 lower-bound fuel units.

Compared with the qualified 2d.6b implementation at `0fe9ea01`, all 795
historical Cell cases preserved outcomes and peak requested bytes.
The 98 graph and 56 retention comparisons preserved work and counters.
Six historical cases used one additional page. Fuel lower bounds changed
by −0.41% to +0.68%. The shared probe including tests grew from 479,602
to 487,558 bytes. The empty-profile frontend Cell grew from 297,766 to
301,634 bytes. Cross-build measurements include code layout and test
changes. They do not isolate registry overhead or establish executable
byte behavior, observable order or production resource qualification.

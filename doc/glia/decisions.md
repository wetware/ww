# Glia decision log

The maintainer's pre-M1 brief restated the source-language decisions below. During review of PR #882, the coordinator recovered the November 27 decisions on command completion, function generalization, exceptional division and private mutable state. This log ties them to public delivery criteria and identifies where the evidence ends. The [language specification](README.md) governs source behavior. Banjul observations are reproducible examples of particular behaviors. Earlier Lisp documents describe the removed language on `archive/glia-final`.

| Decision | Evidence and consequence |
|---|---|
| Use an ML surface with inferred types, immutable bindings and ordinary application. | The brief specifies Hindley–Milner inference. [#866](https://github.com/wetware/ww/issues/866) calls for `let`, `func` and explicit `main ()`. The November 27 decision makes normal unit return from `main ()` a successful command completion. Output requires an explicit operation. |
| Preserve higher-order types, partial application and the conservative value restriction. | [#866](https://github.com/wetware/ww/issues/866) requires a user-defined effect-polymorphic `map`. Creating a partial application evaluates supplied arguments once. Effects in the body run on invocation. November 27 confirms generalization for explicit-argument function definitions. Binding a pure partial application keeps one monomorphic type. [#870](https://github.com/wetware/ww/issues/870) adds an escaping closure over a runtime value. Finite specialization is sufficient only for the first supported programs. |
| Infer transitive effects, distinguish operations from ordinary calls, and check residual effects against pinned signatures. | The brief covers library-defined operations. [#866](https://github.com/wetware/ww/issues/866) requires rejection with a span. [#873](https://github.com/wetware/ww/issues/873) permits local discharge under `!pure` and retains effects performed by the handler. |
| Track typed failure alternatives and recover with `attempt`. | [#870](https://github.com/wetware/ww/issues/870) requires a `Result`. [#873](https://github.com/wetware/ww/issues/873) keeps RPC and suspension visible. Banjul's special `attempt` with a literal fallback demonstrated one rejection path. Neither its integer tags nor its fallback syntax define `Result`. |
| Use signed i32 wrapping arithmetic and explicitly checked operations. | [#866](https://github.com/wetware/ww/issues/866) requires boundary tests on admission. [#870](https://github.com/wetware/ww/issues/870) requires checked add, division toward zero, typed failure at zero and coverage of the unrepresentable quotient. The November 27 decision gives `min_int / -1 = min_int`. |
| Preserve recursion, recursive ADTs, patterns, modules and general closures. | The brief and the parser acceptance criteria in [#870](https://github.com/wetware/ww/issues/870) establish these language features. [#869](https://github.com/wetware/ww/issues/869) owns local representation discovery, including frame roots, capability cleanup and counters above 2³². `Module::name` selects a member. First-class modules are deferred. |
| Private state reads and writes are non-suspending effects. | The November 27 decision confirms that catching a typed failure preserves preceding writes. |
| Preserve E-order, promise pipelining, single-shot suspension and same-Cell interleaving. | [#872](https://github.com/wetware/ww/issues/872) requires a dependent send while the first answer is pending. [#873](https://github.com/wetware/ww/issues/873) requires entry on the same object across suspension. Banjul's earlier Rust mutex serialized one object; the later seat fixture exposed its hold before awaiting payment. Neither trace establishes global completion order. |
| Use capabilities to authorize execution and network access. | [#864](https://github.com/wetware/ww/issues/864) separates compile and execute grants. [#867](https://github.com/wetware/ww/issues/867) scopes tool selection to an effective FHS generation. [#868](https://github.com/wetware/ww/issues/868) uses that authority from the installed command path. The prototype parent held a separately granted `Runtime` for its combined demonstration. |
| Keep resident data pure and shared access fallible. | The brief distinguishes `Map`, `SharedMap` and materialization. The Banjul block fixture exercised present, absent and unavailable outcomes. [#698](https://github.com/wetware/ww/issues/698) owns retention research. [#869](https://github.com/wetware/ww/issues/869) separates heap, ABI and canonical storage representation. |
| Persist evaluated bindings and process identity in each shell session. | [#871](https://github.com/wetware/ww/issues/871) requires one spawn, subsequent wait on the original process, and preservation of prior bindings on failure. Evaluation strategy is an implementation choice. |
| Keep ordinary executable checks independent of the implementation. | [#874](https://github.com/wetware/ww/issues/874) reuses source and diagnostics across compiler generations. The parser and KV state machine exercise the language independently. [#875](https://github.com/wetware/ww/issues/875), [#876](https://github.com/wetware/ww/issues/876) and [#877](https://github.com/wetware/ww/issues/877) own durability, multi-host correctness and history checking respectively. [#878](https://github.com/wetware/ww/issues/878) explicitly separates pure computation from totality and optional proofs. |

## Ratified first-command decisions

On December 3, 2026 the maintainer ratified the following five decisions for #865/#866. Decision 5 also governs checking in #871.

1. The [first ML grammar](frontend-contract.md) groups parameters by juxtaposition and places an optional `!pure` after the final parameter. The initial operation declaration grammar defers compound arguments. Ordinary pair expressions and higher-order functions remain available.
2. Evaluate the callee first. Evaluate each argument once, then apply it before evaluating the next. Evaluate pair fields and arithmetic operands left to right. An escaping failure skips the remaining evaluation.
3. The [byte I/O prelude](command-contract.md) treats all 256 octets as data. A read waits for input and delivers buffered bytes before persistent EOF or typed failure. A successful write requires ordered byte transfer and successful host completion. Never retry a failed write implicitly.
4. The [original v1 core ABI](https://github.com/wetware/ww/blob/6a060a90fc2b36fc6670aff9fe3fd3fa86d63af0/doc/glia/core-abi.md) specified the entry export, allowed imports, signatures and scalar tags. Normal unit completion maps to P3 command success. Uncaught typed failure maps to the P3 error result. Traps and cancellation follow their distinct runtime paths.
5. The [phrase checker](frontend-contract.md) discards all tentative bindings and constraints on rejection, including changes to existing monomorphic type and effect variables. Earlier successful phrases retain their committed refinements.

## Bulk stdout, December 16, 2026

The maintainer ratified [core ABI v2](core-abi.md) for
[#1006](https://github.com/wetware/ww/issues/1006). It supersedes decision 4
for the core interface. The command completion rules remain unchanged.
The scalar ABI never shipped. The builder rejects v1 and mixed versions.

Use one stdout primitive, `write(ptr, len)`. The builder supplies one private
memory32 for the application and adapter when stdout is required. Pure
commands need no memory. A source byte write uses a length-one range.

In the [experiment](../../tests/glia/bulk/README.md) from
[#1009](https://github.com/wetware/ww/pull/1009), a six-byte alembic used
one stream and completion instead of six. The one-byte v2 fixture
cost 169 more component bytes than scalar v1. A separate scalar import
could avoid an application memory import for byte-only commands. It would
add another signature and lowering path without reducing stream counts
for contiguous writes. Revisit that tradeoff if
memory imports or byte-call fuel become a shipping constraint.

Length-one loops retained approximately the scalar overhead.
[#1012](https://github.com/wetware/ww/issues/1012) must qualify explicit
contiguous output in the [standard library](command-contract.md#contiguous-output)
and [frontend](frontend-contract.md#stdout-lowering). Independent byte writes
retain their own observable failure points.

## Bulk stdin, December 16, 2026

The maintainer ratified [`read(ptr, len)`](core-abi.md#stdin) as the only
core input primitive for [#1006](https://github.com/wetware/ww/issues/1006).
The adapter owns one persistent P3 reader and completion future per command
that reads input. The caller owns [one buffered reader](command-contract.md#shared-input-reader)
for `IO::read_byte` and range operations. The shared cursor preserves
prefetched bytes when a parser switches from reading a header byte to
reading a block. Both directions use the same private memory provider.

In the [Cell experiment](https://github.com/wetware/ww/blob/8fee2fdf15dd1117dc83deb5d694b0628cfc5d36/tests/glia/stdin/README.md#measurements),
moving the 4 KiB refill loop from adapter to caller preserved median fuel
and gave overlapping times for 1 MiB (47.7 and 47.2 ms medians).
Direct ranges took 31.4 ms. All three used one stream and 257 reads.
A mixed adapter matched direct range throughput for the header-and-block
case but required a scalar import, reserved storage and an extra copy.
Revisit the mixed adapter if frontends cannot share a cursor or a real
parser shows a material cost for caller buffering. The [frontend contract](frontend-contract.md#stdin-lowering)
records the remaining #1012 and #866 obligations.

## Pipelines and streams

The [language contract](README.md#pipelines-and-incremental-io) applies
equally to command and shell expressions. Preserve input-first forward
application, data-last library conventions, explicit capabilities, incremental
demand and strict UTF-8. Prefer source-backed algorithms. Keep the existing
first-command and installed compiler checkpoints unchanged.

| Question | Decision or evidence required |
|---|---|
| Forward application | [#1135](https://github.com/wetware/ww/issues/1135) checks order and failure traces separately from type and effect judgments. |
| Consumption | [#1136](https://github.com/wetware/ww/issues/1136) compares pull cursors, persistent streams and folds before choosing representation and latent-effect encoding. Include a retained alias and early termination. |
| Binary output | [#1012](https://github.com/wetware/ww/issues/1012) compares byte construction and buffering under the existing ABI. Keep indexing and buffer lifetime decisions open. |
| Text | [#1137](https://github.com/wetware/ww/issues/1137) qualifies decoding across arbitrary splits and defines record boundaries before naming public helpers. |
| Shell | [#871](https://github.com/wetware/ww/issues/871) separates prompt input and program input and qualifies persistent consumption. |
| Library | [#1101](https://github.com/wetware/ww/issues/1101) selects the R3 core. [#1099](https://github.com/wetware/ww/issues/1099) shares copy, substring filter, word count and hex probes across profiles. These probes confer no release commitment on individual APIs. |

### R3 text qualification

Louis ratified versioned Unicode `White_Space` as the default for
general-purpose whitespace splitting. Preserve explicit ASCII splitting and
the five-byte `wc` qualification control. The [text contract](README.md#whitespace-splitting)
records the policy. Selection of the Unicode compatibility version and the
public API remains open.

The [independently reviewed checkpoint](https://github.com/wetware/ww/commit/543c3c7a6f95b2108fc3418f4ac705d0181d46a0)
and [qualification follow-up](https://github.com/wetware/ww/commit/4e6d3f4f6d25cb8588e7adbcb7eed73412f42414)
supply native evidence for strict decoding, exact-limit CR lookahead, and
alias resumption with lossless records. The record policy remains a candidate.
Numeric limits, recovery and suffix handoff require architectural review.
Qualify cancellation during refill with confirmed-zero, confirmed-byte and
uncertain-progress outcomes before exposing reuse after cancellation. Preserve
the [#1136 ownership and failure decision](https://github.com/wetware/ww/issues/1136#issuecomment-7856163302).

## Language design consolidation, December 21, 2026

Use the [language design record](language-design.md) for the extended surface,
including single-bar pipelines, braced matches with `case`, heterogeneous
products, explicit exports and whole-type opacity. The bar replaces the earlier
`|>` spelling while preserving input-first evaluation. Pattern matching takes
its own clause introducer so the two uses cannot compete for the same token.

Preserve the November decisions on irrefutable bindings, typed recovery,
request-local handlers across suspension and the distinction between absent
keys and unavailable data. [Proposed clarifications](language-design.md#proposed-clarifications)
remain reviewable separately. The [delivery boundaries](language-design.md#research-and-delivery)
leave the first-command grammar, ABI and acceptance criteria unchanged.

### Extended grammar and semantics

Keep the Rust seed and generated LALRPOP parser. The G.5 extended grammar
probe had 279 states and no conflicts. Both profiles agreed on 15 M1 files,
including rejection of the syntax control at byte 41. These are syntax checks.
[Parser qualification](parser.md) still covers the bootstrap grammar only.
The [extended rules](language-design.md#parsing-and-formatting) supersede
the adjacent-record proposal. Grouping map arguments to constructors
lets both record spacings denote the same construction.
Indexing and interpolation still depend on contact.

A complete prefix can execute before a following line arrives. A pseudoterminal
control delivered identical bytes for typing and unframed paste. Use the
[submission rules](frontend-contract.md#interactive-submission) in both
clients. The editing probes counted dispatches to a fixture provider.
They did not qualify an installed editor or a production evaluator.

S.1 preserves [exact inference](language-design.md#effects-failures-and-authority)
and checks public ceilings separately. In a finite three-label control,
one satisfying assignment missed seven possible violations. A bound must
cover all promised inputs and possible outcomes. The probe did not
establish a general solver for open recovery. Keep exactness for integer
literals through range checking. Extending exact arithmetic through the
whole expression would reverse the sign of the [i32 example](language-design.md#data-and-sessions).

Of ten discarded function values in the frontend probes, only six were
provably incomplete grouped applications. One deliberately evaluated an
effectful argument. This motivates a [suppressible warning](language-design.md#discard-diagnostics)
without automatic edits. The probes supplied the discard sites.

### Resident map representation

The preferred private R3 implementation is a compressed hash-array
mapped prefix tree (CHAMP). Use logical slot traversal as the reference
model. Keep AVL as the reference alternative.
The [language guarantee](language-design.md#persistent-collections)
concerns the key sequence. Physical nodes, production hashing and exact
profile parameters remain open. Preserve the
[inline storage format](https://github.com/wetware/ww/issues/737) and
[shared collection scope](https://github.com/wetware/ww/issues/698).

The initial collection review (S.2) proposed ascending traversal
to make callback effects reproducible.
S.3 favored AVL because the CHAMP fixture flattened and sorted the entire
map before exposing even one entry. S.3a supersedes that ordering proposal.
A fixed key sequence makes the first three visits reproducible without
requiring a particular sort. Walk occupied slots in digit order, visiting an entry
or descending into its subtree before the next slot. Resolve full hash
ties by a stable comparison of structural key classes. Use original UTF-8
bytes for strings. For floating-point fields, ignore the sign of zero and
NaN payloads and signs when ordering classes. Preserve stored bits for
enumeration. An AVL comparator over
the same digit sequence and tie breaker reproduced this walk. Visiting all
inline entries before children changed the third visible write in one
control. Two individually deterministic implementations can disagree.
The experimental hash and five-bit digits are fixture choices. A versioned
profile must define a reproducible sequence independently of node packing.

The word workload counted 2,441 tokens with 938 distinct UTF-8 keys.
The fixtures used handwritten core Wasm on Wetware `e4076299` with
the Wasmtime 48.0.11 fork at `07f22883`. The table gives approximate
fuel units per traversal. S.3a amortized loop overhead across repeated walks.

| Fixture | First entry | Stop after three | Full walk |
|---|---:|---:|---:|
| S.3 CHAMP with explicit sort | 947,496 | Unmeasured | 947,496 |
| S.3a CHAMP by logical slot | 120 | 255 | 56,178 |
| S.3a AVL by the same slots | 260 | 356 | 53,483 |
| S.3a AVL by key bytes | 206 | 302 | 53,483 |

Counting used about 2.62 million fuel for CHAMP and 5.00 million for
slot-ordered AVL. On 1,024 long common-prefix keys the latter used
4.42 million against CHAMP's 5.30 million. The comparator and hash cache
affect the comparison. S.3 estimated 65,472 bytes for byte-ordered AVL and 75,760 for
CHAMP over 65 word-map versions. These are reachable object layout
estimates excluding strings and collector space. Fuel does not measure
elapsed time. The experiments used Wasmtime and Node/V8 on one arm64 Mac.
The async callback and cancellation controls exercised AVL with host
imports. CHAMP's synchronous journal and exception controls do not establish
suspended execution.

Before choosing production parameters, qualify the following under
[#869](https://github.com/wetware/ww/issues/869),
[#870](https://github.com/wetware/ww/issues/870) and
[#1101](https://github.com/wetware/ww/issues/1101).

- Specify key bytes, hash arithmetic, digit extraction and collision order
  per profile. Replay common vectors across supported hosts, generated code
  and evaluators. Vary insertion, deletion, reinsertion, values, bulk builds
  and retained branches. Check equal contents and identical callback prefixes.
- Bound work for long prefixes and concentrated collisions. Count hashing,
  comparison, node allocation, copying, ordered output and early stopping.
  Measure linked code, fuel, physical allocation, peak live and retained
  storage, collection and release separately. Reconsider AVL if trie
  construction requires excessive compiler machinery or fails resource bounds.
- Trace managed string, closure and predecessor roots through suspended
  callbacks, forced collection, failure and cancellation. Observe writes,
  acknowledgement and cleanup independently. Keep private construction
  from mutating published roots or replaying effects.

## Fixed-width numbers, December 30, 2026

R3 uses a closed primitive family of `u8`, `i32`, `u32`, `i64`, `u64`,
`f32` and `f64`. The alias `Byte` denotes `u8` in every position.
Keep one specialization and hash domain for both spellings. Preserve
`Byte::of_i32` and its optional result during the bootstrap migration.
The defaults are `i32` for integers and `f64` for
floating-point literals. Preserve typed conversions and integer wrapping
with explicit checked alternatives. Keep resident lengths and indices
at `i32` and report capacity exhaustion before growth can wrap. The
structural hash width remains open. Fixed-point decimal arithmetic belongs
in a future standard library.

The [floating-point rules](language-design.md#floating-point-numbers)
separate IEEE arithmetic and explicit IEEE equality from structural
equality. IEEE equality alone would make lookup fail for a NaN key even
when the caller supplied the same key. Structural equality groups same-type
NaNs and equates both zeros. Normalize the corresponding hash inputs
recursively. Qualify equality and hashing together before admitting float
keys. Each replacement stores the latest supplied key bits in the new map.
Preserve the previous representative in every retained predecessor. An
implementation that skips updates based on structural equality alone can
return the wrong sign or NaN payload during enumeration.

Structural equality does not imply representation-level substitutability.
For example, substituting one zero for the other changes the sign of its
reciprocal. Any future transparent computation cache must account for such
observations. R3 adds no memoization machinery.

Require the compiler, commands and persistent shell to agree on rounding,
signed zeros, infinities and canonical arithmetic NaNs. Exercise NaN payloads,
classification, checked arithmetic, retained values and key enumeration in
conformance tests. Keep the command ABI at v2.

## Later decisions

#871 owns the policy for evaluation failure after successful checking. The [session contract](frontend-contract.md) records the recommendation for review. #866/#870 own the public names of checked arithmetic operations and their failure alternatives. #873 owns handler and cancellation details beyond the specified cases, including duplicate-resume diagnostics.

The [Banjul evidence](evidence/README.md) records the historical scalar ABI, fixed promise slots and serialized binding. The production milestones use the accepted language semantics and v2 command interface above.

## Adjacent evidence

Conakry composed the unchanged Banjul program and fixed binding in an ordinary Cell. An independent observer saw the dependent `File.size` call before the `openFile` gate opened. Each explicitly Directory-granted run resumed once, including rejection. Stock `ww run` with its default child membrane reported the missing grant. The method-change probe still required host regeneration and handwritten changes. General-schema bindings and a complete Glia compiler remain implementation work. [Conakry report, #872](https://github.com/wetware/ww/issues/872#issuecomment-7392666614)

Providence's native proxy resolved bounded regions into owner-retaining descriptors. Direct reads in a validated region consumed no additional traversal allowance and survived exhaustion and root release. Resolving descendants remained fallible. Final descriptor release freed the backing once. This supports separating resolution from direct reads. Glia effect and error types, binding generation, dynamic defaults, supported representations, retention limits, WasmGC roots, P3 teardown and revocation still require integration evidence. An empty Glia effect row requires independent proof. [Providence report, #960](https://github.com/wetware/ww/issues/960#issuecomment-7392673880)

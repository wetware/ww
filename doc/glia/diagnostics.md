# Diagnostic presentation and qualification

This document defines the presentation slice for #1077 against
`glia/first-command`. The compiler owns observations and causal evidence.
The independent [`glia-diagnostic`](../../glia/diagnostic) crate owns bounded
human and machine-readable rendering, Unicode display geometry and
source-revision checking. Terminal editing and interactive behavior stay
with #1256 and #871. The structured exchange proposal is in
[diagnostic exchange](diagnostic-exchange.md); `glia.diagnostic.v0` remains
provisional.

## What the compiler exposes

`analysis::Failure::observation()` and `command::Failure::observation()`
return a borrowed `Observation` with `stage`, `class`, an optional `Origin`
and a recorded `Detail`. An `Origin` carries a caller-selected revision and a
half-open UTF-8 byte range. The observation never retains a source buffer.
The full stage table remains in [source analysis](source-analysis.md#observing-a-failure-2e1).

| Record | Available presentation facts | Explicitly absent or optional |
|---|---|---|
| Parse | Revision, range, line, column, expected text, optional found excerpt, parser kind | `found` is `None` for an empty span or end of input; the observation cannot distinguish them. The parser caps `found` without a truncation flag. Diagnostic line and column use Unicode scalar values. |
| Entry, DuplicateOperation, NonExhaustive, RefutablePattern, DuplicateBinder, InfiniteType, Unsupported, InvalidHandle | Stage, class, site when recorded | No secondary cause, conflicting declaration or namespace is retained. |
| Unresolved | Site | Lookup namespace is not retained. |
| NotCallable | Callee prefix and outer constructor | Argument type, component types and refinement history are not retained. |
| Mismatch | Site, expected and actual constructors | Earlier constraining use is not retained. |
| Conflict | Primary equality, label and optional argument, requiring operation, optional selected pin, optional replay links, proof steps and truncation flag | Pin and step replay are optional. Missing replay can coexist with mandatory rejection. A missing pin is not evidence that no annotation existed. |
| Resource | Exact checker error | A global limit or allocation failure has no invented source site. |
| IR, specialization, emission | Failing stage, class, cause, site where recorded | Emission `InvalidPlan.action` is an action index, not a byte offset. Unsupported IR and specialization retain a site only. |
| Interruption | Caller-supplied optional stage and source site | No compiler observation exists for cancellation; the caller must not invent a stage or span. |

Invalid UTF-8, input read failures and stage transport failures currently
bypass `Observation`. They remain compiler and CLI integration requirements.

## Presentation module

`glia-diagnostic` consumes only the public observation API and public origin
types. It does not resolve types, inspect a graph, repeat inference or retain
solver handles. Public entry points are:

- `human` (brief default), `human_detailed` and `human_with(..., HumanDetail)`.
- `json` with schema identifier `glia.diagnostic.v0`.
- `human_observation`, `human_detailed_observation` and `json_observation`.
- `Source { revision, text }` entries. A span is excerpted only from the
  entry whose revision equals `Origin.source`.
- `Limits` for output bytes, source bytes, cumulative scan bytes, excerpt
  lines and excerpt display columns.
- `geometry` for shared grapheme and Unicode display-width primitives.

Human and JSON output share one prepared model. All codes, field names,
class names and the human format below are provisional until the compiler,
CLI and shell owners accept the exchange boundary.

## Unicode display geometry

Presentation and shell callers adopt the same geometry primitives so cursor,
excerpt and marker columns agree. The pinned crates are `unicode-width`
0.2.2 and `unicode-segmentation` 1.13.2. `glia_diagnostic::geometry` exports
`TAB_WIDTH = 4`, `tab_advance`, `grapheme_width` and `text_width`.

- Source is UTF-8. Byte spans remain exact half-open ranges. Invalid ranges
  and non-char-boundary offsets give `invalid_span` and are never sliced.
- Header line and column remain one-based Unicode scalar counts, matching
  parser diagnostics. JSON `line` and `column` use these scalar coordinates.
- Display columns use extended grapheme clusters from
  `unicode-segmentation` and display width from `unicode-width`. Wide CJK
  scalars occupy two cells; combining marks stay attached to their base
  cluster; emoji and ZWJ sequences are measured as one grapheme cluster.
- Tabs expand to the next four-column stop in source-text views and
  diagnostic excerpts. Each tab advance is measured against the current
  display column. The shell editor uses the same source-text tab rule so
  cursor and diagnostic excerpt columns agree.
- Line splitting uses LF. One trailing CR before LF is a terminator and is
  not shown. Controls, U+2028/U+2029, bidi controls (U+061C, U+200E/U+200F,
  U+202A..U+202E, U+2066..U+2069) and BOM U+FEFF escape as ASCII before width
  is measured, preventing terminal control or direction injection.
- Highlighting selects whole grapheme clusters that overlap the byte span.
  An empty span inside a cluster maps to the cluster's start cell. Marker
  length equals display width, so wide and emoji clusters receive two cells
  and combining clusters receive one.
- Long lines choose a display-column window around the highlight, aligned to
  grapheme boundaries. Clipped lines start or end with `...`; clusters are
  never split, and `clipped` records the decision. A bounded window never
  exceeds `max_excerpt_columns`.
- A span crossing more than `max_excerpt_lines` records
  `excerpt_truncated: true` and a human note. This is separate from proof
  truncation.

### Shared alignment regressions

Presentation and shell regression tests use these same vectors. Byte spans
remain unchanged; widths are display columns.

| Input | Width / rendered excerpt |
|---|---|
| `e\u{301}` | 1 column; combining mark stays with base |
| `界` | 2 columns |
| `😀` | 2 columns |
| `👍🏽` | 2 columns; emoji modifier stays in cluster |
| `👩‍👩‍👧‍👦` | 2 columns; ZWJ sequence stays in cluster |
| `🇺🇳` | 2 columns; regional-indicator flag stays in cluster |
| `a\tb` | `a   b`, width 5 in source view (tab stop at column 4) |
| `a\u{202e}b` | `a\u{202e}b` ASCII escape; rendered width 10 |
| `a\ufeffb` | `a\u{feff}b` ASCII escape; rendered width 10 |

More precisely, the diagnostic renderer emits `\u{202e}` and `\u{feff}` as
ASCII text; the table shows the rendered escape sequence. Shell and
diagnostic tests should assert identical widths and that raw controls,
separators, bidi controls and BOM never reach a viewport.

## Progressive disclosure and guidance

Human output has two levels:

- **Brief (default).** Leads with `error: <plain-language description>`,
  followed by annotated source excerpts, essential warnings and optional
  `= help:`. Brief suppresses internal stage names, classification codes,
  byte offsets, proof counts and unavailable optional-evidence notes. It
  preserves the source revision, line and column. Related spans on the same
  source line are combined into one excerpt with labeled marker rows when
  their normalized lines match; otherwise each span renders separately.
  Warnings remain for truncated proofs, unavailable or invalid source and
  line-limited excerpts. Help appears only when it adds useful action or
  classification guidance and does not repeat the headline. The `q h`
  conflict is about 589 bytes in Brief versus 7474 bytes in Detailed.
- **Detailed.** Retains the full bounded evidence view: internal
  stage/class code, revision and byte ranges, every related span, proof step,
  pin and replay link with excerpts, all missing-evidence notes, and the
  existing explanation and action. It remains subject to the output limit.

JSON carries complete bounded evidence plus optional `explanation` and
`action` strings. Guidance is derived only from recorded detail:

- Syntax guidance repeats the recorded expected token and location.
- Unresolved names suggest defining the name or checking spelling without
  claiming a namespace.
- Mismatches name the recorded actual and expected constructors and suggest
  an expression for the expected type.
- Non-callable values name the recorded outer constructor and suggest
  checking argument count or callee definition.
- Effect conflicts name the recorded label and requiring operation; when a
  selected pin is retained they cite the `!pure` restriction.
- Unsupported forms state that no type or effect rejection was recorded.
- Resource limits state that no language verdict was recorded.
- Interruption states that no acceptance or rejection was recorded.

No guidance invents a missing prior use, namespace, component type, source
site or causal step. Missing evidence remains explicit in Detailed and JSON;
Brief keeps essential warnings.

## Source revision and span rules

Detailed and JSON spans always show their revision and byte range. Brief
shows revision, line and column without byte offsets. When a matching source
is supplied, the renderer validates the range and both UTF-8 boundaries
before computing line, column and an excerpt. If no source matches the
revision, the span has source status `unavailable`. If other revisions are
supplied but the exact revision is absent, the status is `revision_mismatch`;
newer source is never sliced for an older span. Invalid ranges and
non-boundary offsets give `invalid_span`. Oversized source and exhausted scan
budget give `source_too_large` and `scan_limit`.

Repeated spans keep their roles and metadata. The first occurrence includes
the excerpt; later duplicate spans omit it and mark `excerpt_omitted:
"duplicate_span"` in JSON. Spans without available source carry
`excerpt_omitted: null` and an empty excerpt.

## Effect evidence

`effect.label` and `effect.argument` preserve the recorded label split.
`effect.required_operation` is the operation site. `effect.pin` carries the
selected explicit pin with `multiple` and optional replay. Each
`effect.steps[]` entry carries its index, reason, derived flag, span, optional
pin and optional replay. Replay entries expose `original`, `usage`,
`binding_origin` and `declaration_origin` spans plus optional derivation
metadata. Instance identities are opaque report-local ordinals assigned by
equality in encounter order. They show whether two replays refer to the same
occurrence; they are not solver handles or stable cross-report IDs.

`effect.proof_truncated` reports compiler truncation. Missing optional replay
and truncation appear in `unavailable` and as human notes. Absence of a pin
is represented by `pin: null`, not fabricated evidence.

### Missing evidence identifiers

Every JSON report includes an `unavailable` array; Detailed human output
renders every matching `note` line. Brief suppresses unavailable optional
evidence and keeps only essential warnings: truncated proof, unavailable or
invalid source, and line-limited excerpts.

| Identifier | Meaning |
|---|---|
| `source_site` | No source site was recorded or supplied. |
| `stage` | Interruption has no known failing stage. |
| `prior_use` | Mismatch has no earlier constraining-use location. |
| `lookup_namespace` | Unresolved has no lookup namespace. |
| `conflicting_declaration` | DuplicateOperation has no earlier declaration site. |
| `argument_type`, `component_types`, `refinement_history` | NotCallable detail is incomplete. |
| `token_excerpt` | Parse recorded no token text; end of input is not inferred. |
| `pin_replay`, `step_replay`, `step_pin_replay` | Optional replay evidence is absent. |
| `proof_steps` | The compiler proof was truncated. |

### Stable report codes (provisional)

Codes combine the stage and recorded cause. Class separates the contract:
`source_rejected` is a language rejection with a source location where
available; `unsupported` is a valid form outside the implemented stage;
`resource_limit` gives no language verdict; `invalid_handle`,
`inconsistent_analysis` and `invalid_plan` are compiler failures;
`interrupted` is cancellation. Severity is `error` for every current report.

| Stage | Codes |
|---|---|
| Parse | `parse.syntax`, `parse.literal_out_of_range`, `parse.source_limit`, `parse.token_limit`, `parse.allocation_failure` |
| Check | `check.entry`, `check.duplicate_operation`, `check.unresolved`, `check.non_exhaustive`, `check.refutable_pattern`, `check.duplicate_binder`, `check.not_callable`, `check.unsupported`, `check.mismatch`, `check.infinite_type`, `check.effect_conflict`, `check.invalid_handle`, `check.resource.<cause>` |
| IR | `ir.unsupported`, `ir.inconsistent_analysis`, `ir.work_limit`, `ir.allocation` |
| Specialization | `specialization.unsupported`, `specialization.inconsistent_analysis`, `specialization.<limit>` |
| Emission | `emission.invalid_plan`, `emission.<limit>` |
| Presentation | `interrupted` |

`<limit>` is the snake-case cause: `work_limit`, `allocation`,
`identity_limit`, `row_limit`, `equality_limit`, `label_limit`,
`label_size_limit`, `node_limit`, `scheme_limit`, `storage_limit`,
`body_limit`, `pending_limit`, `operation_limit`, `call_limit`,
`function_limit`, `local_limit`, `scratch_limit` or `output_limit` as
applicable.

## Bounded rendering

Defaults match the driver's 16 KiB diagnostic allowance: `max_output_bytes`
16 KiB, `max_source_bytes` 1 MiB, `max_scan_bytes` 8 MiB, three excerpt lines
and 120 excerpt columns. Limits are fixed per call and rendering is
deterministic. Wide characters and emoji count by display width, not scalar
count.

If full output exceeds `max_output_bytes`, human output keeps a valid UTF-8
prefix that ends at an extended grapheme boundary and appends one truncation
marker. JSON string values escape the same terminal-control, bidi and BOM set
as human output using JSON `\u....` escapes. JSON output is replaced by a
valid minimal object carrying the schema and original code with
`"truncated":true`, or by `{"truncated":true}` if the limit is smaller. A limit
too small for even that returns `LimitError`. Source scanning charges every
examined byte; exceeding the cumulative budget marks affected spans
`scan_limit` instead of scanning further. Long-line alignment may scan a
clipped line more than once within that budget.

## CLI and CI behavior

This slice adds no CLI flag or public process exit-code contract. The existing
contract remains:

- Successful compilation emits only the accepted binary on stdout, or
  atomically replaces the `-o` destination.
- Diagnostics go to stderr. Stdout stays byte-for-byte binary. A failed
  compilation emits no artifact prefix and exits nonzero.
- A diagnostic transport or rendering failure must not convert a rejection
  into success. A bounded fallback must remain a failure.
- Source rejection, unsupported form, resource limit and interruption are
  distinguished in the diagnostic record. Mapping them to distinct exit codes
  is a consequential CLI decision and requires owner agreement before being
  frozen. The current CLI still exits nonzero for these failures.

CI fixtures live in `glia/diagnostic/tests/fixtures/`. Each case has
`.human` (brief default), `.detailed.human` and `.json` files where
applicable: `source_mismatch`, `source_parse`, `unsupported`, `limit`,
`interrupted`, `conflict` (failed `q h` application), `beginner_syntax`,
`beginner_unbound`, `beginner_not_callable`, `beginner_mismatch`,
`incomplete_input`, `source_unavailable`, `revision_mismatch` and
`unicode_multiline`. They are byte-compared, and the corpus is checked for
progressive disclosure, terminal-safe strings and one-marker ownership, by
`glia/diagnostic/tests/render.rs`.

## Integration contract needed by CLI and shell

### Shell (#871/#1256) — Phase 1 implemented

The native transport build (`default-features = false`) remains free of
`glia-frontend`, `glia-diagnostic` and LALRPOP. The shell Cell enables the
`session` feature, which links `glia-diagnostic` and renders compiler
observations inside the Cell:

- `Shell::evaluate` calls `display::render` before moving the live
  `Submission` into `endpoint.complete`. `EvalError::Check` renders Brief from
  `Failure::observation()` using the exact current submission source (including
  rejected phrases not yet in the store) and retained earlier revision sources
  from the scalar store. Missing revisions stay unavailable. Source collection
  is bounded by a fixed revision set and falls back explicitly on allocation.
- `EvalError::Cancelled` maps to `Report::Interrupted { stage: None, primary:
  None }`. Shell-owned `Admission`, `Fuel`, `CallLimit`, `OperandLimit` and
  `InvalidBody` failures keep the legacy single-line scalar display and never
  fabricate compiler observations.
- The renderer limit is `DISPLAY_BYTES` (4096 bytes) for `Display.text`.
  Compile-time assertions check `3 + DISPLAY_BYTES <= FRAME_BYTES` for the
  `Kind::Reported` payload prefix and keep the existing `GS\x01` wire layout
  unchanged. Renderer fallback text carries one truncation marker and maps to
  `Display.truncated`; native presentation must not append a second marker.
- Native `Editor::event` preserves renderer structural newlines as CRLF,
  sanitizes remaining controls/bidi/BOM and leaves legacy single-line scalar
  display behavior unchanged. It does not add ANSI styling to diagnostic text;
  terminal styling remains a native decision.
- Editor syntax errors raised before a ticket exists (`Kind::Error`) keep the
  existing single-line span/message presentation. They have no compiler source
  revision, and Phase 1 preserves exact revision attribution and the existing
  wire. Effect conflicts are also unreachable through the scalar shell profile
  because it selects no operation prelude; the Cell display path is tested
  against a real compiler `Failure::Conflict` observation. Phase 2's structured
  exchange would carry both cases without inventing revisions or observations.
- Installed PTY qualification covers syntax-error recovery, unbound names, type
  mismatches, cancellation, correction and subsequent successful evaluation,
  pasted/recalled input and Unicode editing. Rendering remains deterministic,
  bounded by 4096 output bytes, 8 MiB cumulative source scan and at most 16
  retained proof steps; existing work and fuel limits are unchanged.

### CLI (#1076/#1077)

The installed CLI currently receives opaque diagnostic lines from the
frontend Cell through the driver. It cannot recover a structured observation
or revision-qualified spans from those lines. Before CLI human excerpts or
JSON output are qualified, the compiler and CLI owners must agree on the
requirements in the [exchange proposal](diagnostic-exchange.md), including:

- bounded structured diagnostic exchange from the frontend Cell to the
  driver and CLI (encoding choice remains open);
- scoped revision identity, source availability and which source revisions
  travel with the record;
- input UTF-8, read, stage transport and cancellation mapping when no
  compiler `Observation` exists;
- transport and renderer truncation ownership without double markers or
  split UTF-8;
- a CLI switch selecting JSON on stderr, while stdout remains reserved for
  the accepted binary artifact.

Pre-dispatch missing-tool and policy diagnostics are a separate admission
record approved jointly with Cape Town. Keep `tool_absent`,
`policy_not_configured` and `cause_unavailable` distinct. Never infer tool
absence from an unavailable status capability. Keep issuer generation
identity separate from `Origin.source` revisions. The requirements and open
issuer questions are in
[admission diagnostics](diagnostic-exchange.md#admission-diagnostics-joint-proposal-with-cape-town).

### Compiler evidence still required (#866)

Presentation cannot recover facts the observation does not retain. Remaining
compiler work includes prior-use sites for mismatches, lookup namespaces for
unresolved names, argument/component/history detail for non-callable values,
conflicting declaration sites, a parse flag separating EOF from empty token
text and signaling excerpt truncation, uniform observations for invalid
UTF-8 and input failures, and source-revision delivery for prelude locations.
No renderer change should infer these facts from spelling or prose.

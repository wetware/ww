# Structured diagnostic exchange proposal

**Status: Proposed for architectural review. No wire format, public CLI switch,
exit-code mapping or public schema is committed.**

Reviewers: Cape Town (architecture and transport envelope), San Antonio
(terminal and shell), Monrovia (compiler evidence and revisions), and the
#1077 presentation owner. This document records requirements and ownership
only. `glia.diagnostic.v0` remains provisional.

## Scope

The exchange carries compiler-owned diagnostic evidence from a producer
(frontend Cell or native shell session) to a consumer (CLI or shell display).
Presentation guidance and terminal styling stay with the consumer. The
exchange does not carry solver state, repeat inference or grant authority.

## Revision identity and source availability

`Origin { source: u32, span }` currently prefixes every span with a
caller-selected revision. It does not establish global uniqueness. Command
source, selected prelude and selected ordinary declarations can each carry
their own revision. The shell consumes revisions monotonically per session.

Required semantics:

- Two distinct source buffers in one consumer session must not share a
  revision identity, including when command and prelude numbers coincide.
- A revision number must not be reused for different source bytes.
  Rejections and cancelled starts consume their revision.
- Every span keeps its exact revision and half-open UTF-8 byte range. The
  consumer must never apply a span to newer source or clamp an invalid range.
- Source bytes remain outside `Observation`. A consumer resolves source by
  revision and supplies it to rendering.

Proposed concepts for review, not final fields:

- A scoped `RevisionKey` (session or producer scope plus revision), or an
  opaque producer-assigned identity, prevents cross-session collisions.
- An optional bounded content digest can bind a source descriptor to the
  exact bytes. Matching revision with different bytes must render as
  unavailable, not as an excerpt.
- Source descriptors may travel separately from evidence records. Choices:
  consumer already owns command source; producer sends prelude or ordinary
  source descriptors; or a bounded source reference supports lookup. The
  full source is up to 1 MiB, so sending every source by default needs a size
  decision.
- A shell must retain the exact rejected submission source beside
  `Rejected::Check`. The current store installs a revision only after
  admission, so `Shell::source(revision)` alone cannot serve rejected
  phrases.
- The frontend Cell owns the selected prelude internally. Either it supplies
  the prelude source descriptor or its diagnostics must render prelude spans
  as source-unavailable. Substituting another revision is forbidden.

## Transport bounds and truncation ownership

Existing bounds are layered:

| Layer | Existing bound |
|---|---|
| Frontend Cell diagnostic text | Fixed 1024-byte buffer per message |
| Driver diagnostics | 16 KiB retained; overflow appends a marker |
| Presentation default | 16 KiB output limit; source scan 8 MiB |
| Source input | 1 MiB in frontend and CLI |
| Compiler proof evidence | At most `MAX_EVIDENCE` (16) retained steps |

Each layer needs a distinct truncation meaning:

1. **Evidence truncation (Monrovia).** The compiler trims optional proof
   steps or replay links before returning a failure. Mandatory classification,
   stage, primary site, effect label, requiring operation and first proof
   step remain reserved. `proof_truncated` and missing optional evidence
   stay explicit.
2. **Producer serialization bound (Monrovia with Cape Town).** Encoding a
   record must respect a declared byte bound. Optional evidence may be
   trimmed with an explicit flag; mandatory fields must fit or the producer
   reports a bounded exchange failure. UTF-8 scalars, grapheme clusters and
   length prefixes must never be cut mid-value.
3. **Transport bound (Cape Town).** Framing must reject or mark an oversized
   record. Silent slicing is forbidden. The transport must not append a
   second truncation marker to a record that already reports producer
   truncation.
4. **Presentation bound (#1077).** Human and JSON output use the renderer's
   own limit. Output fallback sets `truncated`; source excerpt clipping,
   line limits and scan exhaustion remain separate span fields. Rendering
   never mutates compiler evidence.

Open size question: a complete `q h` conflict record is about 13 KiB in the
current JSON fixture, close to the driver's 16 KiB cap. Larger maximum
proofs cannot fit the same cap as human text. Owners must decide whether to
raise the structured cap, trim optional fields at the producer, or use
separate record and human output limits.

## Cancellation and interruption

Interruption has no compiler `Observation`. The supervisor, CLI or shell
supplies it.

- A terminal operation produces one of: accepted artifact, rejection,
  interruption or infrastructure failure. An interrupted operation never
  becomes success.
- An interruption record carries only the stage and revision-qualified site
  that the caller knows. Unknown stage or site stays explicit; no byte zero
  or guessed stage is invented.
- Cancellation before dispatch has no stage. Cancellation during checking
  or lowering may name the reported active stage. Cancellation during
  diagnostic transfer keeps failure status; delivery is best effort and is
  not retried.
- Compiler stages must not reclassify cancellation as a resource limit or
  source error. Effects are never replayed after interruption.
- The shell maps `EvalError::Cancelled` and pending cancellation to the
  interruption presentation. The CLI maps supervisor cancellation to the
  same record.

## Conceptual envelope and record (not wire)

Reviewers should agree on responsibilities before selecting an encoding:

- Envelope: schema version, record kind (`failure` or `interruption`),
  bounded producer evidence record, optional source descriptors, and a
  transport truncation marker.
- Failure record: stage, class, provisional code, severity, primary origin,
  detail fields, effect evidence, missing-evidence identifiers, proof
  truncation flag.
- Revision descriptor: scoped identity, optional byte length and digest.
- Presentation guidance (explanation and action) is derived by the renderer
  from recorded evidence. The exchange does not need to carry terminal
  prose.

Encoding candidates include Cap'n Proto and a versioned length-prefixed
record. Selection, framing, field numbers, compatibility rules and byte
limits require architectural review before any implementation freezes them.

## Review questions

- **Cape Town:** encoding and framing, transport maximum, oversized-record
  behavior, versioning and compatibility.
- **San Antonio:** shell source retention for rejected phrases, cancellation
  stage/site mapping, display frame budgets, and shared Unicode geometry
  (`unicode-width` 0.2.2 and `unicode-segmentation` 1.13.2; see
  [diagnostics](diagnostics.md#unicode-display-geometry)).
- **Monrovia:** scoped revision identity, content binding, prelude and
  ordinary source descriptors, mandatory evidence reservation, truncation
  flags, input UTF-8/read failure observations, and compiler budget for
  serialization.
- **Presentation owner:** renderer limits, progressive disclosure, source
  status reporting and independent fallbacks.

No encoding, CLI switch, exit-code map or wire schema is selected here.

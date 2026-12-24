# Executable forward-application probes

Reusable acceptance fixtures for the agreed executable pipeline slice. The
six unindented source programs are pinned by digest in the parent
[manifest](../manifest.json). Belmopan owns lowering and the
generated-component harness `tests/glia/emission/pipe.rs`; Bandung owns these
source, reference and qualification records. No duplicate harness is added
here.

## Four executable probes

| Probe | Source | Success stdout | Ranges | Events |
|---|---|---|---|---|
| `pipe-scalar` | [pipe-scalar.glia](programs/pipe-scalar.glia) | `42` | `42` | inc `32 -> 33`; double `33 -> 66` |
| `pipe-string` | [pipe-string.glia](programs/pipe-string.glia) | `2f646f6373` (`/docs`) | `/docs` | keep; route `"/about" -> "/docs"` |
| `pipe-effects` | [pipe-effects.glia](programs/pipe-effects.glia) | `494161426216` | `49\|41\|61\|42\|62\|16` | input `I`; stage-1 `A`; callback `a`; stage-2 `B`; callback `b`; output byte `16` |
| `pipe-string-effects` | [pipe-string-effects.glia](programs/pipe-string-effects.glia) | `49432f646f6373` | `49\|43\|2f646f6373` | input `I`; route; callback `C`; output `/docs` |

## Controls

| Control | Source | Expected | Events |
|---|---|---|---|
| `pipe-scalar-reversed` | [pipe-scalar-reversed.glia](programs/pipe-scalar-reversed.glia) | stdout `41` | double `32 -> 64`; inc `64 -> 65` |
| `pipe-string-empty` | [pipe-string-empty.glia](programs/pipe-string-empty.glia) | empty stdout; one empty range | keep empty; output empty range |

The reversed scalar control uses a separate canonical fixture rather than a
whitespace-sensitive substitution. The empty-string control is a separate
fixture, not one of the four main probes.

## Reference expectations

[reference.tsv](reference.tsv) has 18 rows derived by the parent `validate.py`
from the pinned segment and event table:

- One success row for each of the four probes and both controls.
- For `pipe-effects` only, the full failure matrix over its six ranges: for
  `n=1..=6`, `FailTransfer(n)` emits the prefix before range `n` with
  `attempts=n`, `flushes=n-1`; `FailCompletion(n)` emits the prefix through
  range `n` with `attempts=n`, `flushes=n`. Both return a guest failure and
  skip later effects. Empty stdout/ranges use `-`; the empty-string control
  uses `empty` for its one empty range.

## Qualification records

- [checker.tsv](checker.tsv): four probes and two controls checked under Full
  and Guarded planners at Monrovia `glia/1101-collection-prelude` commit
  `66f86cf0`.
- [execution.tsv](execution.tsv): four probes and two controls qualified
  through generated production components at Belmopan
  `glia/1135-forward-application-lowering` commit
  `76f1fa7e1f35529fb1092ac89da52ff00359e26c` (PR #1288; probe commit
  `57dee1bd` ancestor). The harness remains `tests/glia/emission/pipe.rs`.
  Full `FailTransfer`/`FailCompletion` matrix is qualified on `pipe-effects`;
  scalar, string and string-effects probes have write-range failure controls.
- [installed.tsv](installed.tsv): all six fixtures remain blocked by
  `forward-application`, `pipe-lowering` and `installed-library`.

No pipeline source uses `List`/`Map` declarations or `||`. The three pre-IR
rejection controls remain with Belmopan's harness; the collection checker
table also carries the corresponding `pipe-not-callable`,
`pipe-stage-mismatch` and `pipe-partial-weak` rejection cases.

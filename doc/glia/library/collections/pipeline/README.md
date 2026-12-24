# Executable forward-application probes

Reusable acceptance fixtures for the agreed executable pipeline slice. The
four source programs are pinned by digest in the parent [manifest](../manifest.json).
Belmopan owns lowering and the generated-component harness
`tests/glia/emission/pipe.rs`; Bandung owns these source, reference and
qualification records. No duplicate harness is added here.

| Probe | Source | Success stdout | Ranges | Events |
|---|---|---|---|---|
| `pipe-scalar` | [pipe-scalar.glia](programs/pipe-scalar.glia) | `42` | `42` | inc `32 -> 33`; double `33 -> 66` |
| `pipe-string` | [pipe-string.glia](programs/pipe-string.glia) | `2f646f6373` (`/docs`) | `/docs` | keep; route `"/about" -> "/docs"` |
| `pipe-effects` | [pipe-effects.glia](programs/pipe-effects.glia) | `494161426216` | `49\|41\|61\|42\|62\|16` | input `I`; stage-1 `A`; callback `a`; stage-2 `B`; callback `b`; output byte `16` |
| `pipe-string-effects` | [pipe-string-effects.glia](programs/pipe-string-effects.glia) | `49432f646f6373` | `49\|43\|2f646f6373` | input `I`; route; callback `C`; output `/docs` |

## Reference expectations

[reference.tsv](reference.tsv) has 26 rows derived by the parent `validate.py`
from the pinned segment and event table:

- One success row per probe with hex stdout, range hex list, attempts, flushes
  and event order.
- For every probe segment `n`, `FailTransfer(n)` emits the prefix before
  segment `n` with `attempts=n`, `flushes=n-1`, and `FailCompletion(n)` emits
  the prefix through segment `n` with `attempts=n`, `flushes=n`. Both return a
  guest failure and skip all later effects. Empty stdout/ranges use `-`.

## Qualification records

- [checker.tsv](checker.tsv): all four probes checked under Full and Guarded
  planners at Monrovia `glia/1101-collection-prelude` commit `66f86cf0`.
- [execution.tsv](execution.tsv): all four probes and their full write failure
  matrix qualified through generated production components at Belmopan
  `glia/866-string-functions` commit `57dee1bd`; harness remains
  `tests/glia/emission/pipe.rs`.
- [installed.tsv](installed.tsv): all four probes remain blocked by
  `forward-application`, `pipe-lowering` and `installed-library`.

No pipeline source uses `List`/`Map` declarations or `||`. The checker
rejections `pipe-not-callable`, `pipe-stage-mismatch` and `pipe-partial-weak`
remain in the collection checker table and must stop before IR.

# #1101 collection and pipeline acceptance corpus

Pinned acceptance fixtures for the agreed collection surface and executable
forward-application slice: single-bar forward application, `List::map`,
`List::fold`, `Map::get`, `Map::update` and four executable pipeline probes.
This checkpoint adds fixture data, reference expectations and qualification
records only. Checker, lowering, runtime and installation code remain outside
this directory.

The checkpoint is stacked on the `0.1.0-draft.2` inventory proposal. Every
existing inventory file, program and ordinary corpus file remains byte
identical; [manifest.json](manifest.json) records their baseline digests and
[validate.py](validate.py) checks them. The five ordinary entries stay
`Pair::first`, `Pair::second`, `Byte::of_i32`, `Byte::to_i32` and
`Option::fold`.

## Pinned schemes and selection boundary

[collections.schemes.tsv](preludes/collections.schemes.tsv) pins four
caller-supplied module declarations outside the ordinary bootstrap:

| Name | Scheme | Callback / result row |
|---|---|---|
| `List::map` | `('a -> 'b !e) -> list<'a> -> list<'b> !e` | `e` / `e` |
| `List::fold` | `('s -> 'a -> 's !e) -> 's -> list<'a> -> 's !e` | `e` / `e` |
| `Map::get` | `string -> map<'v> -> option<'v>` | pure |
| `Map::update` | `string -> (option<'v> -> option<'v> !e) -> map<'v> -> map<'v> !e` | `e` / `e` |

These are pinned source/prelude declarations with explicit profile
`collections-v1`, not new ordinary registry slots. A caller supplies the
revision-qualified origins when a checker loads the fixture. The fixture
confers no authority and does not authenticate a module. `Map` types, minimal
string-key map literals and single-bar pipes remain language/syntax features.
Duplicate-key literal semantics stay **unspecified**; no fixture uses or
expects a duplicate key.

[collections.prelude](preludes/collections.prelude) is the pinned operation
prelude for fixture observations. It uses the existing prelude grammar and
declares only test effects (`mark`, `stage`, `build`, `value`, `call`, `step`
and `fail(WriteError)`). These declarations grant no runtime authority.

## Qualification layers

The corpus keeps four layers distinct:

1. **Reference expectations.** [pipeline/reference.tsv](pipeline/reference.tsv)
   is derived by `validate.py` from the pinned segment and event data in
   `manifest.json`. It contains the success observation for each of the four
   pipeline probes and every `FailTransfer(n)`/`FailCompletion(n)` row, without
   running the checker, compiler or runtime.
2. **Checker qualification.** Monrovia's historical local result at
   `glia/1101-collection-prelude` commit `66f86cf0` applied 32 of 33 collection
   cases under both planners: 17 `checked`, 11 `Mismatch`, 3 `Conflict` and 1
   `NotCallable` (64 runs), with `pipe-short-circuit` blocked by unimplemented
   `||`. A disposable local composition of that branch at `84edf8ba` with
   Monrovia's short-circuit branch at `165c167b` (including checkpoint
   `cf5e90f3`) at merge `1aa03423` (tree `c3c7291b`) qualified **all 33/33**
   cases: 18 `checked`, 11 `Mismatch`, 3 `Conflict`, 1 `NotCallable` under
   both planners (66 runs). The exact `pipe-short-circuit.glia` fixture checked
   under both planners, and the four pipeline probes and two controls also
   checked. The composition is local and PR #1292 remains open; the historical
   32/33 and composition 33/33 records are kept separately in the manifest.
3. **Generated-component execution.** Belmopan's
   `glia/1135-forward-application-lowering` at `339a4264` (PR #1288; merges
   current integration `081fc18f`, with probe commits `57dee1bd` and
   `76f1fa7e` as ancestors) owns lowering and the `tests/glia/emission/pipe.rs`
   Cell harness. It qualified the four pipeline probes and the full
   `FailTransfer`/`FailCompletion` matrix for all four probes plus the reversed
   scalar control. The empty-string control and three pre-IR rejection
   controls remain inline in the harness. Bandung supplies the reusable source
   and reference fixtures here and does not add a second harness.
4. **Installed qualification.** All 18 collection executable cases, the four
   pipeline probes and both controls remain blocked by authenticated
   source-profile selection, integration of the checker/lowering branches and
   installed compiler/shell replay (`#1120/#1121/#868/#871`). No installed
   claim is made.

## Collection cases

The 33 collection cases use [checker.tsv](checker.tsv),
[executable.tsv](executable.tsv) and [installed.tsv](installed.tsv). All keep
their original paths, columns, declarations, expected verdicts and fixture
bytes; [manifest.json](manifest.json) now pins the collection program,
prelude and scheme digests. [checker.tsv](checker.tsv) records
`locally-qualified` for all 33 cases in composition `1aa03423`, while the
manifest preserves the historical 32/33 result at `66f86cf0`.
[executable.tsv](executable.tsv) and [installed.tsv](installed.tsv) remain
blocked for all 18 positive cases.

| Required dimension | Cases |
|---|---|
| Independent type instantiation | `map-types`, `fold-types`, `map-independent-types` |
| Independent effect rows | `map-rows`, `fold-args`, `map-update-once` |
| Strict evaluation | `pipe-order`, `fold-args`, `map-order-cardinality` |
| Callback ordering and cardinality | `map-order-cardinality`, `fold-order`, `map-update-once` |
| Empty folds and empty maps | `fold-empty`, `map-empty` |
| Nested `Option` presence | `map-nested-option`, `map-independent-types` |
| Persistent map updates | `map-update-persistent`, `map-update-remove` |
| Failure preservation | `map-update-failure` |
| Rejection controls | five pipe/list/map rejection groups |

## Executable pipeline probes

[pipeline/README.md](pipeline/README.md) records the four reusable probes and
two controls. Their unindented source files live in `pipeline/programs/`,
their checker, execution and installed records in
`pipeline/{checker,execution,installed}.tsv`, and their reference matrix in
[pipeline/reference.tsv](pipeline/reference.tsv). `validate.py` pins each
source digest and derives the 30 reference rows from the segment/event data:
six success rows plus the full `FailTransfer`/`FailCompletion` matrices for
all four probes and the reversed scalar control.

[blockers.tsv](blockers.tsv) records owner, local or review state and
dependency for every remaining blocker.

## Preservation and reproduction

The existing `doc/glia/library` inventory, its 54 programs, its validator and
the five-file ordinary fixture corpus are unchanged. The new files do not
modify `ordinary.prelude`, `ordinary.tsv` or `glia/byte_prelude.rs`.

Run the dependency-free structural check from the repository root:

```sh
python3 doc/glia/library/collections/validate.py
python3 doc/glia/library/validate.py
```

The first command verifies the pinned schemes and prelude syntax, layer
separation, blocker closure, absence of duplicate map keys, baseline digests
and the derived pipeline reference matrix. The second re-runs the unchanged
inventory validator. Neither command parses or executes Glia.

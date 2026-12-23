# #1101 collection acceptance corpus

Pinned acceptance fixtures for the agreed collection surface: single-bar
forward application, `List::map`, `List::fold`, `Map::get` and `Map::update`.
This checkpoint is **structural only**. It adds no checker, checked-IR,
lowering, runtime or installation code.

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

## Coverage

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
| Rejection controls | `pipe-partial-weak`, `pipe-not-callable`, `pipe-stage-mismatch`, `map-partial-weak`, `map-reject-*`, `fold-partial-weak`, `fold-reject-*`, `map-update-reject-*`, `map-get-reject-key`, `map-literal-mixed` |

Every case has its own source under [programs](programs). The three tables
separate the qualification layers:

- [checker.tsv](checker.tsv) gives the expected source verdict and the
  feature blockers. All 33 cases are blocked by pending checker pieces:
  forward application, short-circuit disjunction, Option/list patterns, map
  type/literals or pinned declarations.
- [executable.tsv](executable.tsv) gives the expected runtime observation for
  the 18 `checked` cases. All remain blocked by checked-IR/lowering and
  representation work, with `failure-preservation` additionally blocking the
  failure case.
- [installed.tsv](installed.tsv) gives the installed compiler and shell
  requirement for the same 18 cases under profile `collections-v1`. All remain
  blocked by authenticated source distribution and installed qualification.

[blockers.tsv](blockers.tsv) assigns each blocker to its owner and dependency.
No row claims a passed check, compiled artifact or execution result.

## Preservation and reproduction

The existing `doc/glia/library` inventory, its 54 programs, its validator and
the five-file ordinary fixture corpus are unchanged. The new directory is
self-contained and does not modify `ordinary.prelude`, `ordinary.tsv` or
`glia/byte_prelude.rs`.

Run the dependency-free structural check from the repository root:

```sh
python3 doc/glia/library/collections/validate.py
python3 doc/glia/library/validate.py
```

The first command verifies the pinned schemes and prelude syntax, layer
separation, blocker closure, absence of duplicate map keys and baseline
digests. The second re-runs the unchanged inventory validator. Neither command
parses or executes Glia.
